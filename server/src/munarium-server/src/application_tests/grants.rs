// SPDX-License-Identifier: Apache-2.0
use super::*;

const GRANTS: &str = "/v1/application-grants";

#[tokio::test]
async fn grant_registration_is_distinct_from_self_issuance() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    for kind in ["user", "service"] {
        let mut request = registration();
        request["operation_id"] = json!(kind);
        request["registration"]["grant_kind"] = json!(kind);
        let app = post(&f.a, MANAGE, "admin", &request, 200).await["application_id"].clone();
        let issue = json!({"action":"issue_key","application_id":app,"operation_id":format!("{kind}-key"),"expires_at":future()-60});
        let key = post(&f.a, MANAGE, "admin", &issue, 200).await;
        let mut exchange = f.request.clone();
        exchange["application_id"] = app;
        exchange["scopes"] = json!(["query"]);
        post(&f.b, EXCHANGE, key["key"].as_str().unwrap(), &exchange, 403).await;
    }
}

#[tokio::test]
async fn grant_management_lists_only_this_application() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let list = json!({"tenant":f.tenant,"application_id":f.app,"action":"list"});
    let answer = post(&f.a, GRANTS, &f.key, &list, 200).await;
    assert_eq!(answer["grants"], json!([]));
    post(&f.b, GRANTS, "unknown.invalid", &list, 401).await;
}

#[tokio::test]
async fn grant_key_is_checked_before_identity_proof() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let mut request = f.request.clone();
    request["grant"] =
        json!({"purpose":"report","rule_id":"support","identity_token":"not-an-assertion"});
    let locked = f.lock().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        post(&f.b, EXCHANGE, "unknown.invalid", &request, 401),
    )
    .await
    .expect("waiting for registration before checking key");
    locked.rollback().await.unwrap();
    assert_eq!(f.counted_refusals("exchange_refused_unknown").await, [1]);
}

#[test]
fn grant_policy_checks_fail_with_tenant_and_rule_only() {
    let mut errors = Vec::new();
    let mut scopes = vec![
        "ingest",
        "findings",
        "vocabulary",
        "mcp",
        "evidence",
        "capabilities_read",
        "evidence_code",
    ];
    scopes.extend_from_slice(munarium_access::NAMED_PERSON_SCOPES);
    let policy = json!([{"tenant":"example","revision":1,"rules":[{
        "id":"reviewed","application_id":"application-1","purpose":"report","scopes":["query"],
        "access_level":1, "compartments":["manuals"], "runbooks":["support"], "max_ttl_secs":300,
        "principal":{"kind":"user", "issuer":"https://issuer.example","audience":"reports",
                     "subject":"private-selector"}
    }]}]);
    let outbound = munarium_providers::outbound::OutboundPolicy::plaintext_allowed();
    let parse = |v: &Value| crate::applications::Policies::parse(&v.to_string(), &outbound);
    assert!(parse(&policy).is_ok());
    for scope in scopes {
        let mut test = policy.clone();
        test[0]["rules"][0]["scopes"] = json!([scope]);
        errors.push((scope, parse(&test).err()));
    }
    for (field, value) in [
        ("issuer", json!("not a URL")),
        ("group", json!("group")),
        ("audience", json!("")),
    ] {
        let mut test = policy.clone();
        test[0]["rules"][0]["principal"][field] = value;
        errors.push((field, parse(&test).err()));
    }
    for (field, value) in [
        ("max_ttl_secs", json!(901)),
        ("access_level", json!(-1)),
        ("scopes", json!([])),
    ] {
        let mut test = policy.clone();
        test[0]["rules"][0][field] = value;
        errors.push((field, parse(&test).err()));
    }
    let failures: Vec<_> = errors
        .into_iter()
        .filter_map(|(name, e)| {
            (!e.is_some_and(|msg| {
                msg.contains("example")
                    && msg.contains("reviewed")
                    && !msg.contains("private-selector")
            }))
            .then_some(name)
        })
        .collect();
    assert!(failures.is_empty(), "incorrect policy results {failures:?}");
}

use crate::console_oidc::tests::Issuer;

struct GrantFixture {
    first: Arc<AppState>,
    second: Arc<AppState>,
    tenant: String,
    app: String,
    key: String,
    request: Value,
    policy: Value,
}
async fn install(state: &AppState, policy: &Value) {
    let rules = crate::applications::Policies::parse(
        &policy.to_string(),
        &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
    )
    .unwrap();
    rules.activate(state.pg_pool().unwrap()).await.unwrap();
    assert!(state.grant_policies.set(rules).is_ok());
}
impl GrantFixture {
    async fn new(issuer: Option<&Issuer>) -> Option<Self> {
        let tenant = format!("delegation-{}", uuid::Uuid::new_v4());
        let cfg = configuration(&tenant)?;
        Some(Self::build(issuer, tenant, cfg).await)
    }

    async fn for_quota(issuer: Option<&Issuer>) -> Option<(impl Drop, Self)> {
        let (db, url) = crate::quota_tests::isolated_database().await?;
        let tenant = format!("delegation-{}", uuid::Uuid::new_v4());
        let mut cfg = configuration(&tenant)?;
        cfg.database_url = Some(url);
        Some((db, Self::build(issuer, tenant, cfg).await))
    }

    async fn build(issuer: Option<&Issuer>, tenant: String, cfg: Config) -> Self {
        let first = AppState::new(cfg.clone()).await.unwrap();
        let second = AppState::new(cfg).await.unwrap();
        let mut register = registration();
        let kind = if issuer.is_some() { "user" } else { "service" };
        register["registration"]["grant_kind"] = json!(kind);
        let app = post(&first, MANAGE, "admin", &register, 200).await["application_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let key_request = json!({"action":"issue_key","application_id":app,"operation_id":"new-key","expires_at":future()-60});
        let key = post(&first, MANAGE, "admin", &key_request, 200).await["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let principal = if let Some(i) = issuer {
            json!({"kind":"user","issuer":i.url,"audience":"console-test","group":"reporting"})
        } else {
            json!({"kind":"service","service_id":"daily-report","owner":"reports-team","review_at":future(),"suspended":false})
        };
        let policy = json!([{"tenant":tenant,"revision":1,"rules":[{
           "id":"support","application_id":app,"purpose":"report",
           "scopes":["query"],"access_level":1,"compartments":["manuals"],"runbooks":["support"],"max_ttl_secs":120,"principal":principal
        }]}]);
        install(&first, &policy).await;
        install(&second, &policy).await;
        let mut request = json!({"tenant":tenant,"application_id":app,"operation_id":"exchange",
            "grant":{"rule_id":"support","purpose":"report"},
            "scopes":["query"],"access_level":1,"compartments":["manuals"],"runbooks":["support"],"ttl_secs":120});
        if let Some(i) = issuer {
            let mut c = i.claims("alice");
            c["groups"] = json!(["reporting"]);
            request["grant"]["identity_token"] = json!(i.sign(&c, "issuer-key"));
        }
        Self {
            first,
            second,
            tenant,
            app,
            key,
            request,
            policy,
        }
    }
}

#[tokio::test]
async fn grant_permitted_user() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let issue = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    assert_eq!(issue["subject"], "alice");
    assert!(issue["token"].is_string());
}

#[tokio::test]
async fn grant_scheduled_service() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issue = post(&f.second, EXCHANGE, &f.key, &f.request, 200).await;
    assert_eq!(issue["subject"], "daily-report");
    assert!(issue["token"].is_string());
}

#[tokio::test]
async fn grant_requests_are_never_narrowed() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let mut results = Vec::new();
    for (field, value) in [
        ("scopes", json!(["query", "ingest"])),
        ("access_level", json!(2)),
        ("compartments", json!(["other"])),
        ("runbooks", json!(["other"])),
        ("ttl_secs", json!(121)),
        ("ttl_secs", json!(901)),
    ] {
        let mut req = f.request.clone();
        req[field] = value;
        let (status, result) = post_result(&f.first, EXCHANGE, &f.key, &req).await;
        results.push((field, status, result.get("token").is_none()));
    }
    assert!(
        results.iter().all(|(_, s, empty)| *s == 403 && *empty),
        "{results:?}"
    );
    for scope in munarium_access::NAMED_PERSON_SCOPES {
        let mut req = f.request.clone();
        req["scopes"] = json!([scope]);
        post(&f.first, EXCHANGE, &f.key, &req, 403).await;
    }
    let mut other = f.request.clone();
    other["tenant"] = json!("other");
    post(&f.first, EXCHANGE, &f.key, &other, 401).await;
    let mut wrong = f.request.clone();
    wrong["grant"]["identity_token"] =
        json!(issuer.sign(&issuer.claims("out-of-group"), "issuer-key"));
    post(&f.first, EXCHANGE, &f.key, &wrong, 403).await;
    post(&f.second, EXCHANGE, &f.key, &f.request, 200).await;
}

impl GrantFixture {
    async fn use_grant(
        &self,
        state: &AppState,
        issue: &Value,
    ) -> std::result::Result<munarium_access::AccessCtx, crate::error::ApiError> {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {}", issue["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        crate::rest::data_plane_access(state, &headers, issue["uid"].as_str().unwrap(), "query")
            .await
    }

    fn command(&self, action: &str) -> Value {
        json!({"action":action,"tenant":self.tenant,"application_id":self.app})
    }
}

#[tokio::test]
async fn grant_replay_revocation_and_current_policy() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let (a, b) = tokio::join!(
        post_result(&f.first, EXCHANGE, &f.key, &f.request),
        post_result(&f.second, EXCHANGE, &f.key, &f.request)
    );
    assert_eq!((a.0, b.0), (200, 200));
    let (issue, public) = if a.1["token"].is_string() {
        (a.1, b.1)
    } else {
        (b.1, a.1)
    };
    assert!(issue["token"].is_string() && public.get("token").is_none());
    assert_eq!(public["jti"], issue["jti"]);
    let mut changed = f.request.clone();
    changed["access_level"] = json!(0);
    post(&f.second, EXCHANGE, &f.key, &changed, 422).await;
    changed["operation_id"] = json!("different");
    let used = post(&f.second, EXCHANGE, &f.key, &changed, 401).await;
    assert!(used["detail"].as_str().unwrap().contains("already used"));
    let mut lookup = f.command("receipt");
    lookup["operation_id"] = json!("exchange");
    assert_eq!(post(&f.second, GRANTS, &f.key, &lookup, 200).await, public);
    let list = post(&f.second, GRANTS, &f.key, &f.command("list"), 200).await;
    assert_eq!(list["grants"][0]["jti"], issue["jti"]);
    assert!(!list.to_string().contains(issue["token"].as_str().unwrap()));
    let active = f.use_grant(&f.second, &issue).await.is_ok();
    let mut revoke = f.command("revoke");
    revoke["jti"] = issue["jti"].clone();
    revoke["operation_id"] = json!("stop");
    let stopped = post(&f.first, GRANTS, &f.key, &revoke, 200).await;
    assert_eq!(post(&f.second, GRANTS, &f.key, &revoke, 200).await, stopped);
    let rejected = f.use_grant(&f.second, &issue).await;
    assert!(active, "valid user grant must pass on a second replica");
    assert!(matches!(rejected,Err(crate::error::ApiError::Custom(c)) if c.slug=="token-revoked"));
}

#[tokio::test]
async fn grant_service_rule_change_stops_other_replica() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issued = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    let active = f.use_grant(&f.second, &issued).await.is_ok();
    let mut changed = f.policy.clone();
    changed[0]["revision"] = json!(2);
    changed[0]["rules"][0]["principal"]["suspended"] = json!(true);
    let next = AppState::new(f.first.config.clone()).await.unwrap();
    install(&next, &changed).await;
    assert!(f.use_grant(&f.second, &issued).await.is_err());
    assert!(f.use_grant(&next, &issued).await.is_err());
    let mut renewal = f.request.clone();
    renewal["operation_id"] = json!("renew");
    post(&next, EXCHANGE, &f.key, &renewal, 403).await;
    post(&f.second, EXCHANGE, &f.key, &renewal, 403).await;
    assert!(
        active,
        "a valid scheduled report must run under its own identity"
    );
}

#[tokio::test]
async fn grant_interaction_and_turn_use_the_admitting_identity() {
    for user in [true, false] {
        let issuer = Issuer::start().await;
        let Some(f) = GrantFixture::new(user.then_some(&issuer)).await else {
            return;
        };
        let db = f.first.pg_pool().unwrap();
        let issued = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
        let token = issued["token"].as_str().unwrap();
        let jti = issued["jti"].as_str().unwrap();
        let uid = issued["uid"].as_str().unwrap();
        let subject = if user { "alice" } else { "daily-report" };
        assert_ne!(uid, subject);
        assert_ne!(uid, f.app);
        sqlx::query(
            "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments)
            VALUES($1,'report-session',$2,'support@1',1,ARRAY['manuals'])",
        )
        .bind(&f.tenant)
        .bind(uid)
        .execute(db)
        .await
        .unwrap();
        let yaml = r#"apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: {name: support, version: 1}
spec:
  collections: [{name: articles, shape: article@1}]
  steps: [{buildIndex: {}}]
"#;
        sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,'support@1',$2)")
            .bind(&f.tenant)
            .bind(yaml)
            .execute(db)
            .await
            .unwrap();
        let router = crate::rest::router(f.second.clone());
        let turn = Request::post("/v1/sessions/report-session/turns")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"query":"report","complete":false}).to_string(),
            ))
            .unwrap();
        let response = router.clone().oneshot(turn).await.unwrap();
        assert_eq!(response.status(), 200);
        let recorded:Option<String>=sqlx::query_scalar("SELECT application_jti FROM session_turns WHERE tenant_id=$1 AND session_id='report-session' AND ordinal=1")
            .bind(&f.tenant).fetch_one(db).await.unwrap();
        assert_eq!(recorded.as_deref(), Some(jti));
        let history = Request::get("/v1/sessions/report-session")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(history).await.unwrap();
        assert_eq!(response.status(), 200);
        let request = response.headers()["x-munarium-request-id"]
            .to_str()
            .unwrap();
        let trace = Request::get("/v1/audit/sessions/report-session/turns/1")
            .header("authorization", "Bearer admin")
            .header("x-munarium-uid", "manager")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(trace).await.unwrap();
        assert_eq!(response.status(), 200);
        let trace: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        let row=tokio::time::timeout(std::time::Duration::from_secs(4),async {
            loop {
                let record:Option<(Option<String>,Option<String>)>=sqlx::query_as(
                    "SELECT application_id,grant_subject FROM interactions WHERE tenant_id=$1 AND token_jti=$2 AND request_id=$3")
                    .bind(&f.tenant).bind(jti).bind(request).fetch_optional(db).await.unwrap();
                if let Some(row)=record {break row;}
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert_eq!(
            (
                row.0.as_deref(),
                row.1.as_deref(),
                trace["application_id"].as_str(),
                trace["subject"].as_str()
            ),
            (
                Some(f.app.as_str()),
                Some(subject),
                Some(f.app.as_str()),
                Some(subject)
            )
        );
        // The issuance, the turn, the read and the trace each left a record.
        // None of them needed the issuance to name its application.
        assert!(!crate::interactions::LOOKED_UP
            .lock()
            .unwrap()
            .contains(&f.tenant));
        let issued_for: Option<String> = sqlx::query_scalar(
            "SELECT grant_subject FROM application_audit
            WHERE tenant_id=$1 AND event='grant_issued' AND jti=$2 AND request_id IS NOT NULL",
        )
        .bind(&f.tenant)
        .bind(jti)
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(issued_for.as_deref(), Some(subject));
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT row_to_json(a)::text FROM application_audit a WHERE tenant_id=$1
            UNION ALL SELECT row_to_json(i)::text FROM interactions i WHERE tenant_id=$1
            UNION ALL SELECT row_to_json(o)::text FROM application_operations o WHERE tenant_id=$1",
        )
        .bind(&f.tenant)
        .fetch_all(db)
        .await
        .unwrap();
        for secret in [
            Some(token),
            Some(f.key.as_str()),
            f.request["grant"]["identity_token"].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            assert!(rows.iter().all(|r| !r.contains(secret)));
        }
    }
}

#[tokio::test]
async fn grant_flush_matches_each_row_to_its_own_issuance() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issue = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    let uid = issue["uid"].as_str().unwrap();
    let jti = issue["jti"].as_str().unwrap();
    // No yield until flush seals this replica's queue. The same statement
    // must retain both matching and unrelated rows.
    for (id, user, token) in [
        ("a", uid, Some(jti)),
        ("b", "other", Some(jti)),
        ("c", uid, None),
    ] {
        f.second
            .interactions_tx
            .record(crate::interactions::InteractionRecord {
                captured: [false; 2],
                tenant_id: f.tenant.clone(),
                uid: user.into(),
                session_id: None,
                request_id: id.into(),
                plane: "rest",
                method: "GET /v1/collections".into(),
                route_template: None,
                runbook_ref: None,
                collection_ids: None,
                token_jti: token.map(str::to_owned),
                owner: None,
                request: None,
                response: None,
                status: Some(200),
                latency_ms: 1,
            });
    }
    f.second.interactions_tx.flush().await;
    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT request_id, application_id, grant_subject FROM interactions
         WHERE tenant_id=$1 AND request_id IN ('a','b','c') ORDER BY request_id",
    )
    .bind(&f.tenant)
    .fetch_all(f.first.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("a".into(), Some(f.app), Some("daily-report".into())),
            ("b".into(), None, None),
            ("c".into(), None, None),
        ]
    );
    assert!(crate::interactions::LOOKED_UP
        .lock()
        .unwrap()
        .contains(&f.tenant));
}

#[tokio::test]
async fn grant_query_cannot_create_feedback() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issue = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    let feedback = json!({"session_id":"fixture","ordinal":1,"category":"wrong","note":"review"});
    let req = Request::post("/v1/answer-feedback")
        .header(
            "authorization",
            format!("Bearer {}", issue["token"].as_str().unwrap()),
        )
        .header("idempotency-key", "test-feedback")
        .header("content-type", "application/json")
        .body(Body::from(feedback.to_string()))
        .unwrap();
    let res = crate::rest::router(f.second.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body = to_bytes(res.into_body(), 65536).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("cannot submit feedback"));
}

#[tokio::test]
async fn grant_query_cannot_submit_proposals_dispute_or_change_reviews() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issue = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    // Disputes originate in claim processing. There is no separate dispute
    // submission route. Resolving a dispute is a review decision.
    let cases = [
        (
            "/v1/vocabulary-proposals",
            json!({"collection_id":"manuals","revision":0,
            "groups":[["car","automobile"]],"reason":"Both terms appear."}),
            "vocabulary",
        ),
        (
            "/v1/versions/fixture/claims",
            json!({"claim_type":"fact","subject":"fruit",
            "key":"color","value":"blue"}),
            "static token",
        ),
        (
            "/v1/reviews/flag-1",
            json!({"action":"assign","expected_head":0}),
            "review",
        ),
        (
            "/v1/reviews/flag-1",
            json!({"action":"release","expected_head":1}),
            "review",
        ),
        (
            "/v1/reviews/flag-1",
            json!({"action":"decide","decision":"confirm","expected_head":1}),
            "review",
        ),
        (
            "/v1/reviews/flag-1",
            json!({"action":"reopen","expected_head":2}),
            "review",
        ),
        (
            "/v1/reviews/dispute-1",
            json!({"action":"decide","decision":"resolve","expected_head":1}),
            "review",
        ),
    ];
    for (i, (path, body, required)) in cases.into_iter().enumerate() {
        let req = Request::post(path)
            .header(
                "authorization",
                format!("Bearer {}", issue["token"].as_str().unwrap()),
            )
            .header("idempotency-key", format!("grant-review-{i}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = crate::rest::router(f.second.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(res.status(), 403, "{path} {body}");
        let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            problem["detail"].as_str().unwrap().contains(required),
            "{path} {body}: {problem}"
        );
        if required != "static token" {
            assert!(problem["type"]
                .as_str()
                .unwrap()
                .ends_with("/scope-missing"));
        }
    }
}

#[tokio::test]
async fn grant_consumption_is_shared_and_renewal_needs_a_reachable_issuer() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let mut parallel = f.request.clone();
    parallel["operation_id"] = json!("parallel");
    let (one, two) = tokio::join!(
        post_result(&f.first, EXCHANGE, &f.key, &f.request),
        post_result(&f.second, EXCHANGE, &f.key, &parallel)
    );
    let (win, loss, original) = if one.0 == 200 {
        (one, two, &f.request)
    } else {
        (two, one, &parallel)
    };
    assert_eq!((win.0, loss.0), (200, 401));
    assert!(loss.1["detail"].as_str().unwrap().contains("already used"));
    let mut replacement = issuer.claims("alice");
    replacement["groups"] = json!(["reporting"]);
    replacement["jti"] = json!("renewal");
    let mut renewal = f.request.clone();
    renewal["grant"]["identity_token"] = json!(issuer.sign(&replacement, "issuer-key"));
    renewal["operation_id"] = json!("renewal");
    drop(issuer);
    post(&f.second, EXCHANGE, &f.key, &renewal, 503).await;
    let receipt = post(&f.second, EXCHANGE, &f.key, original, 200).await;
    assert_eq!(receipt["jti"], win.1["jti"]);
    assert!(receipt.get("token").is_none());
    assert!(f.use_grant(&f.second, &win.1).await.is_ok());
}

#[tokio::test]
async fn grant_access_checks_history_after_clearance_changes() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let issue = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    let db = f.first.pg_pool().unwrap();
    sqlx::query(
        "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments)
            VALUES($1,'report-session',$2,'support@1',1,ARRAY['manuals'])",
    )
    .bind(&f.tenant)
    .bind(issue["uid"].as_str().unwrap())
    .execute(db)
    .await
    .unwrap();
    let path = "/v1/sessions/report-session";
    let get = |v: &Value| {
        Request::get(path)
            .header(
                "authorization",
                format!("Bearer {}", v["token"].as_str().unwrap()),
            )
            .body(Body::empty())
            .unwrap()
    };
    let router = crate::rest::router(f.second.clone());
    assert_eq!(
        router.clone().oneshot(get(&issue)).await.unwrap().status(),
        200
    );
    let mut changed = f.policy.clone();
    changed[0]["revision"] = json!(2);
    changed[0]["rules"][0]["access_level"] = json!(0);
    let current = AppState::new(f.first.config.clone()).await.unwrap();
    install(&current, &changed).await;
    assert_eq!(router.oneshot(get(&issue)).await.unwrap().status(), 403);
    let mut renewal = f.request.clone();
    renewal["operation_id"] = json!("lower");
    renewal["access_level"] = json!(0);
    let lower = post(&current, EXCHANGE, &f.key, &renewal, 200).await;
    assert_eq!(lower["uid"], issue["uid"]);
    let router = crate::rest::router(current.clone());
    let auth = format!("Bearer {}", lower["token"].as_str().unwrap());
    for request in [
        get(&lower),
        Request::post(format!("{path}/close"))
            .header("authorization", &auth)
            .body(Body::empty())
            .unwrap(),
        Request::post(format!("{path}/turns"))
            .header("authorization", &auth)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"query":"report"}"#))
            .unwrap(),
    ] {
        assert_eq!(router.clone().oneshot(request).await.unwrap().status(), 403);
    }
    let level: i32 = sqlx::query_scalar(
        "SELECT access_level FROM sessions WHERE tenant_id=$1 AND id='report-session'",
    )
    .bind(&f.tenant)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(level, 1);
}

#[tokio::test]
async fn grant_proof_is_consumed_only_for_the_right_audience_and_selector() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let db = f.first.pg_pool().unwrap();
    let mut claims = issuer.claims("alice");
    claims["groups"] = json!(["reporting"]);
    for (field, value, code) in [
        ("aud", json!("other"), 401),
        ("aud", json!(["console-test", "other"]), 401),
        ("hasgroups", json!(true), 403),
        ("_claim_names", json!({"groups":"external"}), 403),
    ] {
        let mut invalid = claims.clone();
        invalid[field] = value;
        let mut request = f.request.clone();
        request["grant"]["identity_token"] = json!(issuer.sign(&invalid, "issuer-key"));
        let problem = post(&f.first, EXCHANGE, &f.key, &request, code).await;
        assert!(problem.get("token").is_none());
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM access_tokens WHERE tenant_id=$1")
        .bind(&f.tenant)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let attempts: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(attempt_count),0)::bigint FROM application_audit
        WHERE tenant_id=$1 AND event='grant_refused_proof' AND refusal_window IS NOT NULL",
    )
    .bind(&f.tenant)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(attempts, 4);
    let mut changed = f.policy.clone();
    changed[0]["revision"] = json!(2);
    let mut rule = changed[0]["rules"][0].clone();
    rule["id"] = json!("overlap");
    rule["principal"].as_object_mut().unwrap().remove("group");
    rule["principal"]["subject"] = json!("alice");
    changed[0]["rules"].as_array_mut().unwrap().push(rule);
    let ambiguous = AppState::new(f.first.config.clone()).await.unwrap();
    install(&ambiguous, &changed).await;
    post(&ambiguous, EXCHANGE, &f.key, &f.request, 403).await;
    changed[0]["revision"] = json!(3);
    changed[0]["rules"][0]["principal"]["group"] = json!("another");
    let subject = AppState::new(f.first.config.clone()).await.unwrap();
    install(&subject, &changed).await;
    let mut request = f.request.clone();
    request["grant"]["rule_id"] = json!("overlap");
    let mut wrong = request.clone();
    wrong["grant"]["identity_token"] = json!(issuer.sign(&issuer.claims("bob"), "issuer-key"));
    post(&subject, EXCHANGE, &f.key, &wrong, 403).await;
    post(&subject, EXCHANGE, &f.key, &request, 200).await;
}

#[tokio::test]
async fn grants_are_owned_by_one_application_and_one_principal() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let mut register = registration();
    register["operation_id"] = json!("second-app");
    register["registration"]["grant_kind"] = json!("user");
    let other = post(&f.first, MANAGE, "admin", &register, 200).await["application_id"].clone();
    let issue_key = |app: &Value, id: &str| json!({"action":"issue_key","operation_id":id,"application_id":app,"expires_at":future()-60});
    let key_result = post(
        &f.first,
        MANAGE,
        "admin",
        &issue_key(&other, "other-key"),
        200,
    )
    .await;
    let other_key = key_result["key"].as_str().unwrap();
    let mut policy = f.policy.clone();
    policy[0]["revision"] = json!(2);
    let mut next = policy[0]["rules"][0].clone();
    next["application_id"] = other.clone();
    next["id"] = json!("second");
    policy[0]["rules"].as_array_mut().unwrap().push(next);
    let state = AppState::new(f.first.config.clone()).await.unwrap();
    install(&state, &policy).await;
    let one = post(&state, EXCHANGE, &f.key, &f.request, 200).await;
    let mut req = f.request.clone();
    req["application_id"] = other.clone();
    req["grant"]["rule_id"] = json!("second");
    let problem = post(&state, EXCHANGE, other_key, &req, 401).await;
    assert!(problem["detail"].as_str().unwrap().contains("already used"));
    let mut claims = issuer.claims("alice");
    claims["groups"] = json!(["reporting"]);
    claims["jti"] = json!("independent");
    req["grant"]["identity_token"] = json!(issuer.sign(&claims, "issuer-key"));
    let two = post(&state, EXCHANGE, other_key, &req, 200).await;
    assert_ne!(two["uid"], one["uid"]);
    let mut list = f.command("list");
    list["application_id"] = other.clone();
    post(&state, GRANTS, &f.key, &list, 401).await;
    let own = post(&state, GRANTS, other_key, &list, 200).await;
    assert_eq!(own["grants"].as_array().unwrap().len(), 1);
    assert_eq!(own["grants"][0]["jti"], two["jti"]);
    let mut revoke = f.command("revoke");
    revoke["operation_id"] = json!("stop");
    revoke["jti"] = two["jti"].clone();
    post(&state, GRANTS, &f.key, &revoke, 404).await;
    let rotated = post(
        &state,
        MANAGE,
        "admin",
        &issue_key(&json!(f.app), "rotated"),
        200,
    )
    .await;
    let receipt = post(
        &state,
        EXCHANGE,
        rotated["key"].as_str().unwrap(),
        &f.request,
        200,
    )
    .await;
    assert_eq!(receipt["jti"], one["jti"]);
    assert!(receipt.get("token").is_none());
    let mut bob = f.request.clone();
    bob["operation_id"] = json!("bob");
    let mut claims = issuer.claims("bob");
    claims["groups"] = json!(["reporting"]);
    bob["grant"]["identity_token"] = json!(issuer.sign(&claims, "issuer-key"));
    let three = post(&state, EXCHANGE, &f.key, &bob, 200).await;
    assert_ne!(one["uid"], three["uid"]);
    let mut lookup = list;
    lookup["action"] = json!("receipt");
    lookup["operation_id"] = json!("bob");
    post(&state, GRANTS, other_key, &lookup, 404).await;
    sqlx::query(
        "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments)
        VALUES($1,'alice-only',$2,'support@1',1,ARRAY['manuals'])",
    )
    .bind(&f.tenant)
    .bind(one["uid"].as_str().unwrap())
    .execute(state.pg_pool().unwrap())
    .await
    .unwrap();
    let read = Request::get("/v1/sessions/alice-only")
        .header(
            "authorization",
            format!("Bearer {}", three["token"].as_str().unwrap()),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        crate::rest::router(state)
            .oneshot(read)
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn grant_current_authority_expiry_and_restore_fence() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let db = f.first.pg_pool().unwrap();
    let issued = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    let jti = issued["jti"].as_str().unwrap();
    assert!(f.use_grant(&f.second, &issued).await.is_ok());
    let tenant = &f.tenant;
    let change = |sql: &'static str| async move {
        sqlx::query(sql).bind(tenant).execute(db).await.unwrap();
    };
    change("UPDATE application_registrations SET state='suspended' WHERE tenant_id=$1").await;
    assert!(
        matches!(f.use_grant(&f.second,&issued).await,Err(crate::error::ApiError::Custom(c)) if c.slug=="application-suspended")
    );
    change("UPDATE application_registrations SET state='active',revision=revision+1 WHERE tenant_id=$1").await;
    assert!(f.use_grant(&f.second, &issued).await.is_err());
    change("UPDATE application_registrations SET revision=revision-1 WHERE tenant_id=$1").await;
    assert!(f.use_grant(&f.second, &issued).await.is_ok());
    change("UPDATE application_grant_policies SET digest='different' WHERE tenant_id=$1").await;
    assert!(f.use_grant(&f.second, &issued).await.is_err());
    let stale = crate::applications::Policies::parse(
        &f.policy.to_string(),
        &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
    )
    .unwrap();
    assert!(stale.activate(db).await.is_err());
    change("UPDATE access_tokens SET expires_at=clock_timestamp()-interval '1 minute' WHERE tenant_id=$1").await;
    assert!(
        matches!(f.use_grant(&f.second,&issued).await,Err(crate::error::ApiError::Custom(c)) if c.slug=="token-expired")
    );
    let response = crate::reports_api::op_revoke_token(&f.first, &f.tenant, jti.into())
        .await
        .unwrap();
    assert!(response.revocation_check_enabled);
    assert!(
        matches!(f.use_grant(&f.second,&issued).await,Err(crate::error::ApiError::Custom(c)) if c.slug=="token-revoked")
    );
    change("DELETE FROM access_tokens WHERE tenant_id=$1").await;
    assert!(f.use_grant(&f.second, &issued).await.is_err());
}

#[tokio::test]
async fn grant_never_outlives_service_review() {
    let Some(f) = GrantFixture::new(None).await else {
        return;
    };
    let mut changed = f.policy.clone();
    let issued = post(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    assert_ne!(issued["uid"], "reports-team");
    for (revision, offset) in [(2, 60), (3, -1)] {
        changed[0]["revision"] = json!(revision);
        changed[0]["rules"][0]["principal"]["review_at"] =
            json!(chrono::Utc::now().timestamp() + offset);
        let next = AppState::new(f.first.config.clone()).await.unwrap();
        install(&next, &changed).await;
        assert!(f.use_grant(&f.second, &issued).await.is_err());
        let mut renewal = f.request.clone();
        renewal["operation_id"] = json!("renew");
        post(&next, EXCHANGE, &f.key, &renewal, 403).await;
    }
}

#[tokio::test]
async fn grant_native_parity() {
    let issuer = Issuer::start().await;
    let Some(f) = GrantFixture::new(Some(&issuer)).await else {
        return;
    };
    let list = f.command("list");
    native(&f.first, GRANTS, "unknown.invalid", &list, 401).await;
    let mut wide = f.request.clone();
    wide["access_level"] = json!(3);
    native(&f.first, EXCHANGE, &f.key, &wide, 403).await;
    let mut issued = native(&f.first, EXCHANGE, &f.key, &f.request, 200).await;
    assert!(issued
        .as_object_mut()
        .unwrap()
        .remove("token")
        .unwrap()
        .is_string());
    assert_eq!(
        post(&f.second, EXCHANGE, &f.key, &f.request, 200).await,
        issued
    );
    assert_eq!(
        post(&f.second, GRANTS, &f.key, &list, 200).await,
        native(&f.first, GRANTS, &f.key, &list, 200).await
    );
    let mut revoke = f.command("revoke");
    revoke["jti"] = issued["jti"].clone();
    revoke["operation_id"] = json!("revoke");
    let result = native(&f.second, GRANTS, &f.key, &revoke, 200).await;
    assert_eq!(result, post(&f.first, GRANTS, &f.key, &revoke, 200).await);
    let mut receipt = f.command("receipt");
    receipt["operation_id"] = json!("revoke");
    assert_eq!(
        result,
        native(&f.first, GRANTS, &f.key, &receipt, 200).await
    );
    revoke["jti"] = json!("different");
    native(&f.second, GRANTS, &f.key, &revoke, 422).await;
    revoke["operation_id"] = json!("missing");
    native(&f.second, GRANTS, &f.key, &revoke, 404).await;
    drop(issuer);
    let mut renewal = f.request.clone();
    renewal["operation_id"] = json!("new");
    native(&f.second, EXCHANGE, &f.key, &renewal, 503).await;
}

#[tokio::test]
async fn quota_counts_grant_actions_and_delegated_tokens_against_both_scopes() {
    use crate::quota_tests::{fresh_window, request};
    use crate::quotas::MINUTE;
    use axum::http::HeaderMap;
    use http_body_util::BodyExt;
    use munarium_proto::mmp::v1 as pb;
    use prost::Message;
    use tonic_types::StatusExt;
    use tower::Layer;

    let Some((_db, f)) = GrantFixture::for_quota(None).await else {
        return;
    };
    let state = &f.first;
    state
        .quotas
        .configure(&state.config.auth, &crate::state::request_hash(b"admin"))
        .unwrap();
    state.fleet.set_environment(&f.tenant);
    crate::replica_fleet::beat(state).await.unwrap();
    let router = crate::rest::router(state.clone());
    for (application, value) in [(None, 7), (Some(&f.app), 5)] {
        let limit = json!({"quota":MINUTE,"value":value,"revision":0,"application_id":application});
        assert_eq!(
            request(&router, "PUT", "/v1/quotas", "admin", limit)
                .await
                .0,
            200
        );
    }
    let list = f.command("list");
    let wrong = format!("{}x", f.key);
    post(state, GRANTS, &wrong, &list, 401).await;
    for app in [None, Some(f.app.as_str())] {
        assert_eq!(
            state
                .quotas
                .usage(&f.tenant, app, MINUTE)
                .await
                .unwrap()
                .used,
            0
        );
    }

    // Use the complete bridge, including admission before decoding the body.
    let list_rpc = || async {
        let message = pb::ServerApiRequest {
            body: serde_json::to_vec(&list).unwrap(),
            ..Default::default()
        }
        .encode_to_vec();
        let mut frame = vec![0];
        frame.extend((message.len() as u32).to_be_bytes());
        frame.extend(message);
        let req = Request::post("/mmp.v1.ServerApiService/ManageApplicationGrants")
            .header("authorization", format!("Bearer {}", f.key))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(tonic::body::BoxBody::new(
                http_body_util::Full::new(bytes::Bytes::from(frame))
                    .map_err(|never| match never {}),
            ))
            .unwrap();
        let service = pb::server_api_service_server::ServerApiServiceServer::new(
            crate::grpc_api::ServerApiSvc::new(state.clone()),
        );
        let layer = crate::middleware::GrpcCaptureLayer {
            state: state.clone(),
        };
        let (parts, body) = layer
            .layer(service)
            .oneshot(req)
            .await
            .unwrap()
            .into_parts();
        (parts, body.collect().await.unwrap())
    };

    fresh_window(state, 8).await;
    let issue = post(state, EXCHANGE, &f.key, &f.request, 200).await;
    let replay = post(state, EXCHANGE, &f.key, &f.request, 200).await;
    assert!(replay.get("token").is_none());
    let (parts, body) = list_rpc().await;
    assert!(
        tonic::Status::from_header_map(&parts.headers).is_none(),
        "grant list refused before dispatch"
    );
    let reply =
        pb::ServerApiResponse::decode(body.to_bytes().get(5..).expect("grant list response frame"))
            .unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["grants"][0]["jti"],
        issue["jti"]
    );
    let mut receipt = f.command("receipt");
    receipt["operation_id"] = f.request["operation_id"].clone();
    assert_eq!(
        post(state, GRANTS, &f.key, &receipt, 200).await["jti"],
        issue["jti"]
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", issue["token"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    crate::quotas::principal(state, &headers).await.unwrap();

    // A refused revocation must leave the issued grant usable.
    let mut revoke = f.command("revoke");
    revoke["jti"] = issue["jti"].clone();
    revoke["operation_id"] = json!("revoke");
    let (status, headers, problem) = request(&router, "POST", GRANTS, &f.key, revoke).await;
    assert_eq!(status, 429);
    assert_eq!(problem["quota"], MINUTE);
    assert!(headers.contains_key("retry-after"));
    f.use_grant(state, &issue).await.unwrap();
    let (parts, body) = list_rpc().await;
    let error = tonic::Status::from_header_map(&parts.headers)
        .or_else(|| body.trailers().and_then(tonic::Status::from_header_map))
        .unwrap();
    assert_eq!(error.code(), tonic::Code::ResourceExhausted);
    assert_eq!(
        error.get_error_details().error_info().unwrap().metadata["quota"],
        MINUTE
    );

    // Five accepted calls leave exactly two for other callers in the tenant.
    for expected in [200, 200, 429] {
        assert_eq!(
            request(&router, "GET", "/v1/limits", "reader", Value::Null)
                .await
                .0,
            expected
        );
    }
}

#[tokio::test]
async fn quota_checks_a_new_grant_proof_before_charging_or_issuing() {
    let issuer = Issuer::start().await;
    let Some((_db, f)) = GrantFixture::for_quota(Some(&issuer)).await else {
        return;
    };
    let state = &f.first;
    state
        .quotas
        .configure(&state.config.auth, &crate::state::request_hash(b"admin"))
        .unwrap();
    state.fleet.set_environment(&f.tenant);
    crate::replica_fleet::beat(state).await.unwrap();
    let limit =
        json!({"quota":"requests_per_minute","value":0,"revision":0,"application_id":f.app});
    let router = crate::rest::router(state.clone());
    assert_eq!(
        crate::quota_tests::request(&router, "PUT", "/v1/quotas", "admin", limit)
            .await
            .0,
        200
    );

    let mut claims = issuer.claims("alice");
    claims["groups"] = json!(["reporting"]);
    claims["aud"] = json!("other");
    let mut invalid = f.request.clone();
    invalid["grant"]["identity_token"] = json!(issuer.sign(&claims, "issuer-key"));
    post(state, EXCHANGE, &f.key, &invalid, 401).await;
    let problem = post(state, EXCHANGE, &f.key, &f.request, 429).await;
    assert_eq!(problem["quota"], crate::quotas::MINUTE);
    let issued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM access_tokens WHERE tenant_id=$1 AND application_id=$2",
    )
    .bind(&f.tenant)
    .bind(&f.app)
    .fetch_one(state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(issued, 0);
}
