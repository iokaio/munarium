// SPDX-License-Identifier: Apache-2.0
use super::*;
use serde_json::{json, Value};

mod sign_in;

struct Fixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    issuer: Issuer,
    tenant: String,
    state: Arc<AppState>,
    rules: String,
}

impl Fixture {
    async fn create() -> Option<Self> {
        Self::configured(true).await
    }
    async fn configured(enabled: bool) -> Option<Self> {
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok()?;
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        let tenant = format!("approvals-{}", uuid::Uuid::new_v4().simple());
        let rules=format!("version: 1
approvals: [source.retention.deny, source.retention.erase, index.promote, collection.index.activate, shape.index.activate, token.issue, token.revoke, application.register, application.replace, application.set-state, application.issue-key, application.revoke-key, console-session.revoke]
operators:
  - {{match: {{subject: proposer}}, tenant: {tenant}, server: mgmt}}
  - {{match: {{subject: reviewer}}, tenant: {tenant}, server: mgmt}}
  - {{match: {{subject: other-login}}, tenant: {tenant}, server: mgmt}}
");
        let rules = if enabled {
            rules
        } else {
            rules
                .lines()
                .filter(|line| !line.starts_with("approvals:"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        std::fs::write(&path, &rules).unwrap();
        let mut config = test_config(AuthMode::Static(vec![
            ("m".into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            ("w".into(), tenant.clone(), crate::config::StaticRole::Rw),
        ]));
        config.store = StoreKind::Postgres;
        config.source_store = crate::config::SourceStoreConfig::Pg;
        config.database_url = Some(url);
        config.db_max_conns = 6;
        let state = proxy_test_state(&issuer, config, &path, true).await;
        let fleet = test_fleet();
        state.fleet.set_environment(&fleet);
        crate::replica_fleet::beat(&state).await.unwrap();
        assert!(matches!(
            crate::replica_fleet::enable(state.pg_pool().unwrap(), &fleet, 1, "test")
                .await
                .unwrap(),
            crate::replica_fleet::Change::Changed(_)
        ));
        Some(Self {
            _dir: dir,
            path,
            issuer,
            tenant,
            state,
            rules,
        })
    }

    async fn write(&self, url: &str, credential: &str, body: Value) -> Response {
        send(
            &self.state,
            axum::http::Request::post(url)
                .header("authorization", format!("Bearer {credential}"))
                .header("x-munarium-uid", "proposer")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }
}

#[tokio::test]
async fn two_person_static_writes_are_refused() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    // Removing policy from disk does not change the deployment until a restart.
    std::fs::write(
        &f.path,
        f.rules
            .lines()
            .filter(|line| !line.starts_with("approvals:"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let app = json!({"name":"sample","owner":"operator","scopes":["query"],"access_level":1,"compartments":[],"runbooks":[],"max_ttl_secs":60,"expires_at":chrono::Utc::now().timestamp()+3600});
    let mut unexpected = Vec::new();
    for (url, token, body) in [
        (
            "/v1/source-retention",
            "m",
            json!({"path":"example.txt","action":"deny"}),
        ),
        (
            "/v1/source-retention",
            "m",
            json!({"path":"example.txt","action":"deny-and-erase-pg-original"}),
        ),
        (
            "/v1/collections/recipes/activate-index",
            "w",
            json!({"index_version_id":"v1"}),
        ),
        (
            "/v1/index-artifacts/v1/promote",
            "w",
            json!({"expected_staged_generation":1}),
        ),
        ("/v1/indexes/notes%401/build", "w", json!({})),
        ("/v1/indexes/notes%401/build?activate=true", "w", json!({})),
        (
            "/v1/access-tokens",
            "m",
            json!({"uid":"observer","access_level":1,"scopes":["query"]}),
        ),
        ("/v1/access-tokens/example/revoke", "m", json!({})),
        (
            "/v1/application-grants",
            "m",
            json!({"tenant":f.tenant,"application_id":"app","operation_id":"deny","action":"revoke","jti":"example"}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"register","operation_id":"register","registration":app}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"replace","operation_id":"replace","application_id":"app","revision":1,"registration":app}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"set_state","operation_id":"suspend","application_id":"app","revision":1,"state":"suspended"}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"issue_key","operation_id":"issue","application_id":"app","expires_at":123}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"revoke_key","operation_id":"revoke","application_id":"app","key_id":"key"}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"bind_workload","operation_id":"bind","application_id":"app","workload":{
                "issuer":"https://issuer.example","subject":"job","stable_id":"job","expires_at":123}}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"unbind_workload","operation_id":"unbind","application_id":"app","workload_id":"workload"}),
        ),
        (
            "/v1/applications",
            "m",
            json!({"action":"revoke_token","operation_id":"cancel","application_id":"app","jti":"example"}),
        ),
    ] {
        let action = body["action"].as_str().unwrap_or(url).to_string();
        let response = f.write(url, token, body).await;
        let status = response.status();
        let problem = body_string(response).await;
        if status != StatusCode::FORBIDDEN
            || !problem.contains("two-person-approval")
            || !problem.contains("approvals")
        {
            unexpected.push((action, status));
        }
    }
    assert!(unexpected.is_empty(), "{unexpected:?}");
    assert_eq!(
        f.write(
            "/v1/source-retention",
            "m",
            json!({"path":"example.txt","action":"hold"})
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn two_person_grpc_refuses_the_same_change() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let Some(f) = Fixture::create().await else {
        return;
    };
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let mut req = tonic::Request::new(pb::ServerApiRequest {
        body: serde_json::to_vec(&json!({"path":"example.txt","action":"deny"})).unwrap(),
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", "Bearer m".parse().unwrap());
    let status = grpc.change_source_retention(req).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
    assert!(status.message().contains("approvals"));
}

struct Person {
    token: String,
    handle: String,
    csrf: String,
}
impl Fixture {
    async fn login(&self, subject: &str, oid: &str) -> Person {
        let mut claims = self.issuer.claims(subject);
        claims["oid"] = json!(oid);
        let token = self.issuer.sign(&claims, "issuer-key");
        let response =
            proxy_request(&self.state, "/admin/approvals", Some(&token), None, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let handle = cookie_set(&response, SESSION_COOKIE).unwrap();
        let csrf = csrf_in(&body_string(response).await).unwrap();
        Person {
            token,
            handle,
            csrf,
        }
    }

    async fn act(&self, p: &Person, url: &str, fields: &[(&str, &str)]) -> Response {
        let mut form = reqwest::Url::parse("https://console.example/").unwrap();
        form.query_pairs_mut()
            .append_pair("_csrf", &p.csrf)
            .extend_pairs(fields.iter().copied());
        proxy_request(
            &self.state,
            url,
            Some(&p.token),
            Some(&p.handle),
            form.query(),
        )
        .await
    }

    async fn file(&self, p: &Person, other: &Person, command: Value) -> (String, String) {
        let response = self
            .act(
                p,
                "/admin/approvals",
                &[
                    ("reason", "reason-marker"),
                    ("command", &command.to_string()),
                ],
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let url = response.headers()["location"].to_str().unwrap().to_owned();

        let page = body_string(
            proxy_request(
                &self.state,
                &url,
                Some(&other.token),
                Some(&other.handle),
                None,
            )
            .await,
        )
        .await;
        assert!(page.contains("reason-marker"));
        let digest = page
            .split_once("name=\"digest\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        (url, digest)
    }

    async fn decide(&self, p: &Person, url: &str, digest: &str, decision: &str) -> Response {
        self.act(p, url, &[("digest", digest), ("decision", decision)])
            .await
    }
}

#[tokio::test]
async fn two_person_different_named_operators_execute_once() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let alias = f.login("other-login", "staff-1").await;
    let command = json!({"action":"token.issue","request":{"uid":"change-marker","access_level":1,"scopes":["query"]}});
    let (url, digest) = f.file(&first, &second, command.clone()).await;
    let count = || async {
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .len()
    };
    for person in [&first, &alias] {
        assert_eq!(
            f.decide(person, &url, &digest, "approve").await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        f.decide(&second, &url, "wrong", "approve").await.status(),
        StatusCode::CONFLICT
    );
    std::fs::write(
        &f.path,
        f.rules.replace("subject: proposer", "subject: removed"),
    )
    .unwrap();
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    std::fs::write(
        &f.path,
        f.rules.replace("subject: reviewer", "subject: removed"),
    )
    .unwrap();
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    std::fs::write(&f.path, &f.rules).unwrap();
    assert_eq!(
        proxy_request(
            &f.state,
            "/admin/approvals",
            Some(&second.token),
            Some(&second.handle),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    std::fs::write(&f.path, "version: broken").unwrap();
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    std::fs::write(&f.path, &f.rules).unwrap();
    assert_eq!(count().await, 0);
    let (a, b) = tokio::join!(
        f.decide(&second, &url, &digest, "approve"),
        f.decide(&second, &url, &digest, "approve")
    );
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    let rows = crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
        .await
        .unwrap()
        .tokens;
    assert_eq!(rows.len(), 1);
    let mut disclosures = 0;
    for response in [a, b, f.decide(&second, &url, &digest, "approve").await] {
        let page = body_string(response).await;
        assert!(page.contains(&rows[0].jti));
        assert!(page.contains("approved"));
        if page.contains("Copy this credential now") {
            disclosures += 1
        }
    }
    assert_eq!(disclosures, 1);
    let replay = body_string(f.decide(&second, &url, &digest, "approve").await).await;
    assert!(!replay.contains("eyJ") && !replay.contains("Copy this credential now"));
    assert_eq!(count().await, 1);
    for (action, subject) in [
        ("approval.file", "proposer"),
        ("approval.approve", "reviewer"),
    ] {
        let events = audit_rows(&f.state, &f.tenant, action).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].subject.as_deref(), Some(subject));
        assert_eq!(events[0].decision_id.as_deref(), url.rsplit('/').next());
        let event = serde_json::to_string(&events[0]).unwrap();
        assert!(!event.contains("change-marker") && !event.contains("reason-marker"));
    }
    let (url, digest) = f.file(&first, &second, command).await;
    assert_eq!(
        f.decide(&second, &url, &digest, "decline").await.status(),
        StatusCode::OK
    );
    let response = f.decide(&second, &url, &digest, "approve").await;
    assert!(body_string(response).await.contains("declined"));
    assert_eq!(count().await, 1);
    assert_eq!(
        audit_rows(&f.state, &f.tenant, "approval.decline")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn two_person_target_change_prevents_source_denial() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let command = json!({"action":"source.retention.deny","path":"example.txt"});
    let (url, digest) = f.file(&first, &second, command).await;
    assert_eq!(
        f.write(
            "/v1/source-retention",
            "m",
            json!({"path":"example.txt","action":"hold"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::CONFLICT
    );
    let response = f
        .write(
            "/v1/source-retention",
            "m",
            json!({"path":"example.txt","action":"release-hold"}),
        )
        .await;
    let target: Value = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(target["denied"], false);
}

#[tokio::test]
async fn two_person_typed_admin_cannot_issue_or_revoke() {
    use munarium_proto::mmp::v1::{self as pb, admin_service_server::AdminService};
    let Some(f) = Fixture::create().await else {
        return;
    };
    let grpc = crate::grpc_platform::AdminSvc {
        state: f.state.clone(),
    };
    let mut issue = tonic::Request::new(pb::IssueAccessTokenRequest {
        uid: "observer".to_string(),
        scopes: vec!["query".to_owned()],
        ..Default::default()
    });
    issue
        .metadata_mut()
        .insert("authorization", "Bearer m".parse().unwrap());
    let mut revoke = tonic::Request::new(pb::RevokeAccessTokenRequest {
        jti: "example".into(),
    });
    revoke
        .metadata_mut()
        .insert("authorization", "Bearer m".parse().unwrap());
    let issue = grpc.issue_access_token(issue).await.err();
    let revoke = grpc.revoke_access_token(revoke).await.err();
    for result in [issue, revoke] {
        let status = result.expect("approval is required");
        assert_eq!(status.code(), tonic::Code::PermissionDenied);
        assert!(status.message().contains("approvals"));
    }
    assert!(
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .is_empty()
    );
}

#[tokio::test]
async fn two_person_promotion_requires_approval_on_the_bridge() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let Some(f) = Fixture::create().await else {
        return;
    };
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let mut req = tonic::Request::new(pb::ServerApiRequest {
        path_parameters: [("index_version_id".to_string(), "v1".to_string())]
            .into_iter()
            .collect(),
        body: serde_json::to_vec(&json!({"expected_staged_generation":1})).unwrap(),
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", "Bearer w".parse().unwrap());
    let status = grpc.promote_artifact(req).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
    assert!(status.message().contains("approvals"));
}

#[tokio::test]
async fn two_person_shape_activation_is_refused_on_the_bridge() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let Some(f) = Fixture::create().await else {
        return;
    };
    f.add_note("one.txt").await;
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let build = |activate: Option<&str>| {
        let mut req = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: [("shape_ref".to_string(), "notes@1".to_string())]
                .into_iter()
                .collect(),
            query_parameters: activate
                .map(|value| pb::ServerApiParameter {
                    name: "activate".into(),
                    value: value.into(),
                })
                .into_iter()
                .collect(),
            ..Default::default()
        });
        req.metadata_mut()
            .insert("authorization", "Bearer w".parse().unwrap());
        grpc.build_index(req)
    };
    for activate in [None, Some("true")] {
        let status = build(activate).await.unwrap_err();
        assert_eq!(status.code(), tonic::Code::PermissionDenied);
        assert!(status.message().contains("approvals"));
    }
    let reply = build(Some("false")).await.unwrap().into_inner();
    let built: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(built["active"], false);
}

impl Fixture {
    async fn add_note(&self, name: &str) {
        self.state
            .retrieval_for(&self.tenant)
            .unwrap()
            .put_source("", "text/plain", name, Some("notes@1"), name.as_bytes())
            .await
            .unwrap();
    }

    async fn build_notes(&self, query: &str) -> Value {
        let response = self
            .write(
                &format!("/v1/indexes/notes%401/build{query}"),
                "w",
                json!({}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_str(&body_string(response).await).unwrap()
    }

    async fn serving_notes(&self) -> Option<(String, u64)> {
        match self
            .state
            .retrieval_for(&self.tenant)
            .unwrap()
            .index_version("notes@1")
            .await
        {
            Ok(version) => Some((version.id, version.event_watermark)),
            Err(munarium_core::KernelError::NotFound { .. }) => None,
            Err(error) => panic!("{error}"),
        }
    }

    async fn approve_target(
        &self,
        person: &Person,
        (url, digest): &(String, String),
        confirm: &str,
        credential: &str,
    ) -> StatusCode {
        self.act(
            person,
            url,
            &[
                ("digest", digest),
                ("decision", "approve"),
                ("confirm", confirm),
                ("rw_token", credential),
            ],
        )
        .await
        .status()
    }
}

/// The decision names one finished version and the version it replaces.
#[tokio::test]
async fn two_person_shape_activation_binds_the_version_and_the_one_it_replaces() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    let command = |index: &str, expected: Option<&str>| {
        json!({"action":"shape.index.activate","shape_ref":"notes@1",
            "index_version_id":index,"expected_active":expected})
    };

    f.add_note("one.txt").await;
    let one = f.build_notes("?activate=false").await;
    assert_eq!(one["active"], false);
    let one = one["index_version"].as_str().unwrap().to_string();
    assert_eq!(f.serving_notes().await, None);

    // A version that does not exist, or a wrong current version, is not filed.
    for (body, status) in [
        (command("missing", None), StatusCode::UNPROCESSABLE_ENTITY),
        (command(&one, Some("missing")), StatusCode::CONFLICT),
    ] {
        let response = f
            .act(
                &first,
                "/admin/approvals",
                &[("reason", "sample"), ("command", &body.to_string())],
            )
            .await;
        assert_eq!(response.status(), status);
    }

    let request = f.file(&first, &second, command(&one, None)).await;
    let duplicate = f.file(&first, &second, command(&one, None)).await;
    for (confirm, credential) in [("notes@1", "w"), (one.as_str(), "m")] {
        assert_eq!(
            f.approve_target(&second, &request, confirm, credential)
                .await,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        f.approve_target(&first, &request, &one, "w").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.serving_notes().await, None);
    // Building the unchanged sources again leaves the request valid.
    assert_eq!(f.build_notes("?activate=false").await["index_version"], one);
    assert_eq!(
        f.approve_target(&second, &request, &one, "w").await,
        StatusCode::OK
    );
    assert_eq!(f.serving_notes().await.unwrap().0, one);
    assert_eq!(
        f.approve_target(&second, &duplicate, &one, "w").await,
        StatusCode::CONFLICT
    );

    // Another version becomes active between the request and the decision.
    f.add_note("two.txt").await;
    let two = f.build_notes("?activate=false").await;
    let two = two["index_version"].as_str().unwrap().to_string();
    f.add_note("three.txt").await;
    let three = f.build_notes("?activate=false").await;
    let three = three["index_version"].as_str().unwrap().to_string();
    let request = f.file(&first, &second, command(&two, Some(&one))).await;
    retrieval.activate_index("notes@1", &three).await.unwrap();
    assert_eq!(
        f.approve_target(&second, &request, &two, "w").await,
        StatusCode::CONFLICT
    );
    assert_eq!(f.serving_notes().await.unwrap().0, three);

    // The requested version itself changes between the request and the decision.
    let request = f.file(&first, &second, command(&two, Some(&three))).await;
    sqlx::query("UPDATE index_versions SET watermark_seq=7 WHERE tenant_id=$1 AND id=$2")
        .bind(&f.tenant)
        .bind(&two)
        .execute(f.state.pg_pool().unwrap())
        .await
        .unwrap();
    assert_eq!(
        f.approve_target(&second, &request, &two, "w").await,
        StatusCode::CONFLICT
    );

    // An index of a collection with the same shape is no valid target.
    let col = retrieval
        .ensure_collection("articles", "notes@1", 1, &[], None)
        .await
        .unwrap();
    let source = retrieval
        .put_source("", "text/plain", "four.txt", None, b"four")
        .await
        .unwrap()
        .0;
    retrieval.bind_source(&col.id, &source, None).await.unwrap();
    let other = retrieval
        .build_collection_index(&col.id, 400, 1, false)
        .await
        .unwrap();
    let response = f
        .act(
            &first,
            "/admin/approvals",
            &[
                ("reason", "sample"),
                ("command", &command(&other.id, Some(&three)).to_string()),
            ],
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.serving_notes().await.unwrap().0, three);

    let actions: Vec<(String, i64)> = sqlx::query_as(
        "SELECT action,count(DISTINCT subject) FROM console_actions
          WHERE tenant_id=$1 AND action IN ('approval.file','approval.approve')
            AND outcome='ok' GROUP BY action ORDER BY action",
    )
    .bind(&f.tenant)
    .fetch_all(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(
        actions,
        [("approval.approve".into(), 1), ("approval.file".into(), 1)]
    );
}

#[tokio::test]
async fn two_person_unconfigured_shape_build_still_activates() {
    let Some(f) = Fixture::configured(false).await else {
        return;
    };
    f.add_note("one.txt").await;
    let one = f.build_notes("").await;
    assert_eq!(one["active"], true);
    let one = one["index_version"].as_str().unwrap().to_string();
    f.add_note("two.txt").await;
    let two = f.build_notes("?activate=false").await;
    assert_eq!(two["active"], false);
    assert_eq!(f.serving_notes().await.unwrap().0, one);
    assert_eq!(
        f.build_notes("?activate=true").await["index_version"],
        two["index_version"]
    );
    assert_eq!(f.serving_notes().await.unwrap().0, two["index_version"]);
}

#[tokio::test]
async fn two_person_shared_session_cannot_file_or_self_approve() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let login = proxy_request(
        &f.state,
        "/admin/login?token=1",
        None,
        None,
        Some("token=m"),
    )
    .await;
    let handle = cookie_set(&login, SESSION_COOKIE).unwrap();
    let cookie = session_cookie(&handle);
    assert_eq!(
        get_with_cookie(&f.state, "/admin/approvals", &cookie)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let (page, csrf) = page_csrf(&f.state, TOKEN_REVIEW, &handle).await;
    let form = token_confirmation(&page, &csrf);
    assert_eq!(
        post_with_cookie(&f.state, "/admin/tokens/issue", &cookie, &form)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .is_empty()
    );
}
#[test]
fn two_person_an_unknown_duplicate_or_blank_action_stops_startup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operators.yaml");
    for list in [
        "['']",
        "[unknown.action]",
        "[token.issue, token.issue]",
        "[view]",
        "[source.retention.hold]",
    ] {
        std::fs::write(
            &path,
            format!("version: 1\napprovals: {list}\noperators: []\n"),
        )
        .unwrap();
        assert!(
            crate::console_identity::IdentityMap::open(path.clone()).is_err(),
            "{list}"
        );
    }
}
#[tokio::test]
async fn two_person_memory_is_closed_to_unnamed_callers() {
    let issuer = Issuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operators.yaml");
    std::fs::write(
        &path,
        "version: 1\napprovals: [token.issue]\noperators: []\n",
    )
    .unwrap();
    let state = proxy_test_state(&issuer, test_config(static_auth()), &path, true).await;
    let response = send(
        &state,
        axum::http::Request::post("/v1/access-tokens")
            .header("authorization", "Bearer m")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                json!({"uid":"observer","access_level":1,"scopes":["query"]}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(body_string(response).await.contains("two-person-approval"));
}

#[tokio::test]
async fn two_person_expired_request_fails_and_cannot_be_looked_up_by_another_tenant() {
    use munarium_store_pg::console_approvals as store;
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let command = json!({"action":"token.issue","request":{"uid":"change-marker","access_level":1,"scopes":["query"]}});
    let (url, _) = f.file(&first, &second, command).await;
    let pool = f.state.pg_pool().unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let original = uuid::Uuid::parse_str(url.rsplit('/').next().unwrap()).unwrap();
    assert!(store::get(&mut conn, "another-tenant", original)
        .await
        .is_err());
    let mut value = store::get(&mut conn, &f.tenant, original)
        .await
        .unwrap()
        .request;
    let id = uuid::Uuid::now_v7();
    let expiry = chrono::Utc::now().timestamp() - 1;
    value["id"] = json!(id);
    value["expires"] = json!(expiry);
    value.sort_all_objects();
    let digest = crate::state::request_hash(&serde_json::to_vec(&value).unwrap());
    store::file(&mut conn, &f.tenant, id, &value, &digest, expiry)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(
        f.decide(
            &second,
            &format!("/admin/approvals/{id}"),
            &digest,
            "approve"
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert!(
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .is_empty()
    );
}

// The mirror reads its artifact root from the process environment.
// Give just this test a disposable file store without changing other tests.
fn run_with_local_artifacts(test: &str) -> bool {
    const CHILD: &str = "CONSOLE_APPROVAL_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    if std::env::var_os("MUNARIUM_TEST_DATABASE_URL").is_none() {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("dashboard::tests::approval_tests::{test}"),
        ])
        .env(CHILD, "1")
        .env("MUNARIUM_DATASTORE_ARTIFACT_STORE", "file")
        .env_remove("MUNARIUM_DATASTORE_ARTIFACT_ROOT")
        .env_remove("MUNARIUM_DATASTORE_STAGING_ROOT")
        .env("MUNARIUM_DATASTORE_LOCAL_ROOT", root.path())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success() && log.contains("1 passed"), "{log}");
    false
}

impl Fixture {
    async fn staged(&self) -> munarium_store_pg::ArtifactCatalog {
        use munarium_store_pg::{artifacts::NewArtifact, BindingSlot};
        let catalog = self.state.mirror_context(&self.tenant).unwrap().catalog;
        catalog
            .insert_sealed(&NewArtifact {
                index_version_id: "v1".into(),
                artifact_id: "artifact-a".into(),
                engine_id: "test".into(),
                format_version: 1,
                artifact_uri: "example".into(),
                artifact_plan: json!({}),
                artifact_plan_sha256: "a".repeat(64),
                artifact_manifest: json!({}),
                bytes_len: 1,
                file_count: 1,
                built_by: None,
                attempt_id: None,
                parts: Vec::new(),
            })
            .await
            .unwrap();
        catalog
            .mark_verified("v1", "artifact-a", "test")
            .await
            .unwrap();
        catalog
            .bind_new("v1", BindingSlot::Staged, "artifact-a", "test", None)
            .await
            .unwrap();
        catalog
    }
}

#[tokio::test]
async fn two_person_explicit_indexes_check_the_pointer_and_data_plane_authority() {
    if !run_with_local_artifacts(
        "two_person_explicit_indexes_check_the_pointer_and_data_plane_authority",
    ) {
        return;
    }
    use munarium_store_pg::BindingSlot;
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let catalog = f.staged().await;
    let promotion = json!({"expected_staged_generation":1,"expected_serving_generation":0});
    assert_eq!(
        f.write("/v1/index-artifacts/v1/promote", "w", promotion)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(catalog
        .binding("v1", BindingSlot::Serving)
        .await
        .unwrap()
        .is_none());
    let (url,digest)=f.file(&first,&second,json!({"action":"index.promote","index_version_id":"v1","expected_staged_generation":1})).await;
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.act(
            &second,
            &url,
            &[
                ("digest", &digest),
                ("decision", "approve"),
                ("confirm", "v1"),
                ("rw_token", "w")
            ]
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        catalog
            .binding("v1", BindingSlot::Serving)
            .await
            .unwrap()
            .unwrap()
            .artifact_id,
        "artifact-a"
    );
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    let col = retrieval
        .ensure_collection("articles", "article@1", 1, &[], None)
        .await
        .unwrap();
    let (source, _, _) = retrieval
        .put_source(
            "",
            "text/plain",
            "example.txt",
            Some("article@1"),
            b"sample text",
        )
        .await
        .unwrap();
    retrieval.bind_source(&col.id, &source, None).await.unwrap();
    let index = retrieval
        .build_collection_index(&col.id, 400, 1, false)
        .await
        .unwrap();
    assert_eq!(
        f.write(
            &format!("/v1/collections/{}/activate-index", col.id),
            "w",
            json!({"index_version_id":index.id})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let command = json!({"action":"collection.index.activate","index_version_id":index.id,"collection_id":col.id,"expected_active":null});
    let (url, digest) = f.file(&first, &second, command.clone()).await;
    let (stale, old) = f.file(&first, &second, command).await;
    assert_eq!(
        f.act(
            &second,
            &url,
            &[
                ("digest", &digest),
                ("decision", "approve"),
                ("confirm", &col.id),
                ("rw_token", "m")
            ]
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert!(retrieval
        .active_collection_index(&col.id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        f.act(
            &second,
            &url,
            &[
                ("digest", &digest),
                ("decision", "approve"),
                ("confirm", &col.id),
                ("rw_token", "w")
            ]
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        retrieval.active_collection_index(&col.id).await.unwrap(),
        Some(index.id)
    );
    assert_eq!(
        f.act(
            &second,
            &stale,
            &[
                ("digest", &old),
                ("decision", "approve"),
                ("confirm", &col.id),
                ("rw_token", "w")
            ]
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn two_person_unconfigured_retention_and_promotion_still_run() {
    if !run_with_local_artifacts("two_person_unconfigured_retention_and_promotion_still_run") {
        return;
    }
    let Some(f) = Fixture::configured(false).await else {
        return;
    };
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    retrieval
        .put_source("", "text/plain", "example.txt", None, b"sample")
        .await
        .unwrap();
    assert_eq!(
        f.write(
            "/v1/source-retention",
            "m",
            json!({"action":"deny-and-erase-pg-original","path":"example.txt"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let catalog = f.staged().await;
    assert_eq!(
        f.write(
            "/v1/index-artifacts/v1/promote",
            "w",
            json!({"expected_staged_generation":1})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(catalog
        .binding("v1", munarium_store_pg::BindingSlot::Serving)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn two_person_application_key_is_disclosed_once_and_registration_changes_invalidate_pending_keys(
) {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let (url, digest) = f
        .file(
            &first,
            &second,
            json!({"action":"application","request":crate::application_tests::registration()}),
        )
        .await;
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::OK
    );
    let receipt =
        munarium_store_pg::console_approvals::recent(f.state.pg_pool().unwrap(), &f.tenant)
            .await
            .unwrap()
            .pop()
            .unwrap()
            .receipt
            .unwrap();
    let id = receipt["application"]["application_id"].as_str().unwrap();
    let describe = json!({"action":"describe","application_id":id});
    assert_eq!(
        f.write("/v1/applications", "m", describe.clone())
            .await
            .status(),
        StatusCode::OK
    );
    let request = json!({"action":"application","request":{"action":"issue_key","operation_id":"key1","application_id":id,"expires_at":chrono::Utc::now().timestamp()+1800}});
    let (url, digest) = f.file(&first, &second, request.clone()).await;
    let (stale, old) = f.file(&first, &second, request).await;
    let response = f.decide(&second, &url, &digest, "approve").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_string(response)
        .await
        .contains("Copy this credential now"));
    assert!(
        !body_string(f.decide(&second, &url, &digest, "approve").await)
            .await
            .contains("Copy this credential now")
    );
    assert_eq!(
        f.decide(&second, &stale, &old, "approve").await.status(),
        StatusCode::CONFLICT
    );
    let after: Value =
        serde_json::from_str(&body_string(f.write("/v1/applications", "m", describe).await).await)
            .unwrap();
    assert_eq!(after["keys"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn two_person_latest_verified_group_loss_blocks_a_pending_request() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let mut first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    std::fs::write(
        &f.path,
        f.rules.replace("subject: proposer", "group: approvers"),
    )
    .unwrap();
    let mut claims = f.issuer.claims("proposer");
    claims["oid"] = json!("staff-1");
    claims["groups"] = json!(["approvers"]);
    first.token = f.issuer.sign(&claims, "issuer-key");
    let command = json!({"action":"token.issue","request":{"uid":"example","access_level":1,"scopes":["query"]}});
    let (url, digest) = f.file(&first, &second, command.clone()).await;
    let (other_url, other_digest) = f.file(&first, &second, command).await;
    let mut expired = claims.clone();
    expired["exp"] = json!(1);
    expired["groups"] = json!([]);
    let invalid = f.issuer.sign(&expired, "issuer-key");
    let unrelated = f.issuer.sign(&f.issuer.claims("unmapped"), "issuer-key");
    for (token, status) in [
        (invalid, StatusCode::UNAUTHORIZED),
        (unrelated, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            proxy_request(
                &f.state,
                "/admin/approvals",
                Some(&token),
                Some(&first.handle),
                None
            )
            .await
            .status(),
            status
        );
    }
    assert_eq!(
        f.decide(&second, &other_url, &other_digest, "decline")
            .await
            .status(),
        StatusCode::OK
    );
    claims["groups"] = json!([]);
    let removed = f.issuer.sign(&claims, "issuer-key");
    assert_eq!(
        proxy_request(
            &f.state,
            "/admin/approvals",
            Some(&removed),
            Some(&first.handle),
            None
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .is_empty()
    );
}

#[tokio::test]
async fn two_person_revoke_invalidates_pending_requests_and_uses_the_same_token_policy() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let third = f.login("other-login", "staff-3").await;
    let issued = f
        .state
        .tokens
        .issue(
            "test",
            &f.tenant,
            serde_json::from_value(json!({"uid":"example","access_level":1,"scopes":["query"]}))
                .unwrap(),
        )
        .await
        .unwrap();
    let jti = issued.jti;
    for (url, body) in [
        (format!("/v1/access-tokens/{jti}/revoke"), json!({})),
        (
            "/v1/applications".into(),
            json!({"action":"revoke_token","application_id":"example","operation_id":"test","jti":jti}),
        ),
        (
            "/v1/application-grants".into(),
            json!({"action":"revoke","tenant":f.tenant,"application_id":"example","operation_id":"test","jti":jti}),
        ),
    ] {
        assert_eq!(
            f.write(&url, "m", body).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let command = json!({"action":"token.revoke","jti":jti});
    let (url, digest) = f.file(&first, &second, command.clone()).await;
    let session = crate::console_sessions::list(&f.state, &f.tenant)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.subject.as_deref() == Some("proposer"))
        .unwrap();
    let (revoke, key) = f
        .file(
            &third,
            &second,
            json!({"action":"console-session.revoke","session_id":session.session_id}),
        )
        .await;
    assert_eq!(
        f.decide(&second, &revoke, &key, "approve").await.status(),
        StatusCode::OK
    );
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::FORBIDDEN
    );
    let (url, digest) = f.file(&third, &second, command).await;
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn two_person_source_cleanup_starts_only_after_approval() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    let (source, _, _) = retrieval
        .put_source("", "text/plain", "cleanup.txt", None, b"sample")
        .await
        .unwrap();
    let body = json!({"action":"deny-and-erase-pg-original","path":"cleanup.txt"});
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let mut req = tonic::Request::new(pb::ServerApiRequest {
        body: serde_json::to_vec(&body).unwrap(),
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", "Bearer m".parse().unwrap());
    let refusal = grpc.change_source_retention(req).await.unwrap_err();
    assert_eq!(refusal.code(), tonic::Code::PermissionDenied);
    assert!(refusal.message().contains("approvals"));
    assert_eq!(
        f.write("/v1/source-retention", "m", body).await.status(),
        StatusCode::FORBIDDEN
    );
    let (url, digest) = f
        .file(
            &first,
            &second,
            json!({"action":"source.retention.erase","path":"cleanup.txt"}),
        )
        .await;
    retrieval
        .assert_sources_readable(std::slice::from_ref(&source))
        .await
        .unwrap();
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::OK
    );
    assert!(retrieval.assert_sources_readable(&[source]).await.is_err());
}

#[tokio::test]
async fn two_person_proxy_and_direct_compare_the_verified_directory_object() {
    use crate::console_sessions::{create_direct, new_session_id, SessionCreation};
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let other = f.login("reviewer", "staff-2").await;
    let (url, digest) = f
        .file(
            &first,
            &other,
            json!({"action":"source.retention.deny","path":"sample.txt"}),
        )
        .await;
    let sessions = ConsoleSessionSettings::enabled();
    let proxy = super::direct_tests::settings(&f.path, &f.issuer.url, ("", ""), &sessions).unwrap();
    let direct = AppState::new_with_console_proxy(f.state.config.clone(), sessions, proxy)
        .await
        .unwrap();
    direct.fleet.set_environment(&f.state.fleet.environment());
    for (subject, oid, expected) in [
        ("other-login", "staff-1", StatusCode::FORBIDDEN),
        ("reviewer", "staff-2", StatusCode::OK),
    ] {
        let mut claims = f.issuer.claims(subject);
        claims["oid"] = json!(oid);
        let claims: crate::console_oidc::Claims = serde_json::from_value(claims).unwrap();
        let auth = direct.console.proxy.as_ref().unwrap();
        let (tenant, mut op) = auth.mapping.resolve(&claims, None).await.unwrap();
        op.sign_in = SignInKind::Oidc;
        let SessionCreation::Created(handle) = create_direct(
            &direct,
            &tenant,
            &op,
            claims.mapping_inputs(&auth.verifier.audience),
            new_session_id(),
        )
        .await
        .unwrap() else {
            panic!("direct sign-in required")
        };
        let response = proxy_request(&direct, &url, None, Some(&handle), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let csrf = csrf_in(&body_string(response).await).unwrap();
        let form = format!("_csrf={csrf}&digest={digest}&decision=approve");
        let response = proxy_request(&direct, &url, None, Some(&handle), Some(&form)).await;
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn two_person_custom_roles_need_the_target_read_and_action_at_decision() {
    let Some(f) = Fixture::create().await else {
        return;
    };
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let rules = format!(
        "version: 1
approvals: [token.issue]
roles:
  - {{name: author, permissions: [approvals.read, approval.file, tokens.read, token.issue]}}
  - {{name: checker, permissions: [approvals.read, approval.approve, tokens.read, token.issue]}}
operators:
  - {{match: {{subject: proposer}}, tenant: {0}, server: author}}
  - {{match: {{subject: reviewer}}, tenant: {0}, server: checker}}
",
        f.tenant
    );
    std::fs::write(&f.path, &rules).unwrap();
    let command = json!({"action":"token.issue","request":{"uid":"example","access_level":1,"scopes":["query"]}});
    let (url, digest) = f.file(&first, &second, command).await;
    assert_eq!(
        f.decide(&second, &url, &digest, "decline").await.status(),
        StatusCode::FORBIDDEN
    );
    for right in ["approval.file", "approval.approve"] {
        std::fs::write(&f.path, rules.replace(&format!("{right}, "), "")).unwrap();
        assert_eq!(
            f.decide(&second, &url, &digest, "approve").await.status(),
            StatusCode::FORBIDDEN,
            "missing {right}"
        );
        for reduced in ["tokens.read", "token.issue"] {
            let changed = rules.replace(
                &format!("{right}, tokens.read, token.issue"),
                &format!("{right}, {reduced}"),
            );
            std::fs::write(&f.path, changed).unwrap();
            assert_eq!(
                f.decide(&second, &url, &digest, "approve").await.status(),
                StatusCode::FORBIDDEN,
                "{right} with {reduced}"
            );
        }
    }
    assert!(
        crate::reports_api::op_list_tokens(&f.state, &f.tenant, None, false)
            .await
            .unwrap()
            .tokens
            .is_empty()
    );
    std::fs::write(&f.path, rules).unwrap();
    assert_eq!(
        f.decide(&second, &url, &digest, "approve").await.status(),
        StatusCode::OK
    );
}
