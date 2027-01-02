// SPDX-License-Identifier: Apache-2.0
//! Workload sign-in on two replicas with an issuer of its own. No cloud is used.
use super::*;
use crate::console_oidc::tests::Issuer;

const GRANTS: &str = "/v1/application-grants";
const JOB: &str = "system:serviceaccount:reports:job";
const REFUSED: &str = "unauthenticated: invalid application credential";

struct Fixture {
    a: Arc<AppState>,
    b: Arc<AppState>,
    issuer: Issuer,
    tenant: String,
    app: String,
    audience: String,
    policy: Value,
}

fn load(policy: &Value) -> std::result::Result<crate::applications::Policies, String> {
    crate::applications::Policies::parse(
        &policy.to_string(),
        &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
    )
}

async fn install(state: &AppState, policy: &Value) -> munarium_core::Result<()> {
    let policies = load(policy).unwrap();
    policies.activate(state.pg_pool().unwrap()).await?;
    assert!(state.grant_policies.set(policies).is_ok());
    Ok(())
}

impl Fixture {
    async fn new(kind: Option<&str>, uses: i32) -> Option<Self> {
        let tenant = format!("workload-{}", uuid::Uuid::new_v4());
        let config = configuration(&tenant)?;
        let a = AppState::new(config.clone()).await.unwrap();
        let b = AppState::new(config).await.unwrap();
        let installation =
            munarium_store_pg::application_workloads::installation(a.pg_pool().unwrap())
                .await
                .unwrap();
        let audience = format!("munarium/{installation}/{tenant}");
        let issuer = Issuer::start().await;
        let mut f = Self {
            a,
            b,
            issuer,
            tenant,
            app: String::new(),
            audience,
            policy: Value::Null,
        };
        f.app = f.register("first", kind).await;
        f.policy = json!([{"tenant":f.tenant,"revision":1,"rules":[],"workloads":[{
            "issuer":f.issuer.url,"audience":f.audience,
            "stable_id":"/kubernetes.io/serviceaccount/uid","uses_per_token":uses}]}]);
        let rights = json!({"application_id":f.app,"purpose":"report","scopes":["query"],
            "access_level":1,"compartments":["manuals"],"runbooks":["support"],"max_ttl_secs":120});
        let rule = |id: &str, principal: Value| {
            let mut rule = rights.clone();
            rule["id"] = json!(id);
            rule["principal"] = principal;
            rule
        };
        f.policy[0]["rules"] = match kind {
            Some("user") => json!([rule(
                "people",
                json!({"kind":"user","issuer":f.issuer.url,"audience":"console-test","group":"readers"})
            )]),
            Some(_) => json!([rule(
                "nightly",
                json!({"kind":"service","service_id":"report-job","owner":"records team",
                    "review_at":future(),"suspended":false})
            )]),
            None => json!([]),
        };
        install(&f.a, &f.policy).await.unwrap();
        install(&f.b, &f.policy).await.unwrap();
        Some(f)
    }

    async fn register(&self, operation: &str, kind: Option<&str>) -> String {
        let mut request = registration();
        request["operation_id"] = json!(operation);
        if let Some(kind) = kind {
            request["registration"]["grant_kind"] = json!(kind);
        }
        post(&self.a, MANAGE, "admin", &request, 200).await["application_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn binding(&self, operation: &str, subject: &str, stable_id: &str) -> Value {
        json!({"action":"bind_workload","operation_id":operation,"application_id":self.app,
            "workload":{"issuer":self.issuer.url,"subject":subject,"stable_id":stable_id,
                "expires_at":future()-60}})
    }

    async fn bind(&self, operation: &str, stable_id: &str) -> Value {
        post(
            &self.a,
            MANAGE,
            "admin",
            &self.binding(operation, JOB, stable_id),
            200,
        )
        .await
    }

    fn claims(&self, stable_id: &str) -> Value {
        let mut claims = self.issuer.claims(JOB);
        claims["aud"] = json!([self.audience]);
        claims["jti"] = json!(uuid::Uuid::new_v4());
        claims["kubernetes.io"] = json!({"namespace":"reports",
            "serviceaccount":{"name":"job","uid":stable_id}});
        claims
    }

    fn token(&self, stable_id: &str) -> String {
        self.issuer.sign(&self.claims(stable_id), "issuer-key")
    }

    fn request(&self, operation: &str) -> Value {
        json!({"tenant":self.tenant,"application_id":self.app,"operation_id":operation,
            "scopes":["query"],"access_level":1,"compartments":["manuals"],
            "runbooks":["support"],"ttl_secs":120})
    }

    async fn usable(&self, state: &AppState, issued: &Value) -> bool {
        let bearer = issued["token"].as_str().unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
        let uid = issued["uid"].as_str().unwrap_or(&self.app);
        crate::rest::data_plane_access(state, &headers, uid, "query")
            .await
            .is_ok()
    }

    /// Without a valid signature a bound identity in any state gets the same
    /// answer as one that was never bound.
    async fn reveals_nothing(&self, name: &str, stable_id: &str) {
        let mut answers = Vec::new();
        for subject in [JOB, "system:serviceaccount:reports:never-bound"] {
            let mut claims = self.claims(stable_id);
            claims["sub"] = json!(subject);
            let bearer = self.issuer.sign(&claims, "other-key");
            let (status, mut body) =
                post_result(&self.b, EXCHANGE, &bearer, &self.request(name)).await;
            assert_eq!(status, 401, "{name}");
            assert_eq!(body["detail"], REFUSED, "{name}");
            let fields = body.as_object_mut().unwrap();
            fields.retain(|field, _| matches!(field.as_str(), "type" | "title" | "detail"));
            answers.push(body);
        }
        assert_eq!(answers[0], answers[1], "{name}");
    }

    async fn refusals(&self, event: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT coalesce(sum(attempt_count),0)::bigint FROM application_audit
             WHERE tenant_id=$1 AND application_id=$2 AND event=$3",
        )
        .bind(&self.tenant)
        .bind(&self.app)
        .bind(event)
        .fetch_one(self.a.pg_pool().unwrap())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn workload_token_takes_the_place_of_a_key_once() {
    let Some(f) = Fixture::new(None, 1).await else {
        return;
    };
    let token = f.token("uid-1");
    post(&f.a, EXCHANGE, &token, &f.request("early"), 401).await;
    assert_eq!(f.refusals("exchange_refused_unknown").await, 1);
    // One body sent twice: a later expiry time would make it another request.
    let binding = f.binding("bind", JOB, "uid-1");
    let bound = post(&f.a, MANAGE, "admin", &binding, 200).await;
    let workload = bound["workload_id"].as_str().unwrap();
    assert_eq!(post(&f.a, MANAGE, "admin", &binding, 200).await, bound);

    // A request wider than the registration does not use up the token.
    for (field, value) in [
        ("scopes", json!(["query", "ingest"])),
        ("access_level", json!(3)),
        ("compartments", json!(["other"])),
        ("runbooks", json!(["other"])),
        ("ttl_secs", json!(301)),
    ] {
        let mut wider = f.request(field);
        wider[field] = value;
        post(&f.a, EXCHANGE, &token, &wider, 403).await;
    }
    let issued = native(&f.b, EXCHANGE, &token, &f.request("issue"), 200).await;
    assert!(issued["token"].is_string());
    assert_eq!(issued["key_id"], workload);
    assert_eq!(issued["application_id"], f.app);
    assert!(f.usable(&f.a, &issued).await);

    // The same request again settles an uncertain answer on either replica,
    // also with a later token. It never returns the credential.
    for (state, bearer) in [(&f.a, token.clone()), (&f.b, f.token("uid-1"))] {
        let receipt = post(state, EXCHANGE, &bearer, &f.request("issue"), 200).await;
        assert_eq!(receipt["jti"], issued["jti"]);
        assert!(receipt.get("token").is_none());
    }
    for state in [&f.a, &f.b] {
        let used = post(state, EXCHANGE, &token, &f.request("again"), 401).await;
        assert!(used["detail"].as_str().unwrap().contains("already used"));
    }
    assert_eq!(f.refusals("workload_refused_reuse").await, 2);
    let next = post(&f.a, EXCHANGE, &f.token("uid-1"), &f.request("next"), 200).await;
    assert_ne!(next["jti"], issued["jti"]);

    let describe = json!({"action":"describe","application_id":f.app});
    let shown = post(&f.b, MANAGE, "admin", &describe, 200).await;
    assert_eq!(shown["workloads"][0]["workload_id"], workload);
    assert_eq!(shown["workloads"][0]["subject"], JOB);
    assert!(shown["workloads"][0]["last_used_at"].is_string());
    assert!(!shown.to_string().contains(&token));
}

#[tokio::test]
async fn workload_token_must_match_the_binding_exactly() {
    let Some(f) = Fixture::new(None, 1).await else {
        return;
    };
    f.bind("bind", "uid-1").await;
    let now = chrono::Utc::now().timestamp();
    let other = Issuer::start().await;
    let mut results = Vec::new();
    for (name, field, value) in [
        ("audience", "aud", json!("console-test")),
        ("second audience", "aud", json!([f.audience, "other"])),
        ("expired", "exp", json!(now - 90)),
        ("old", "iat", json!(now - 700)),
        ("a day old", "iat", json!(now - 86_400)),
        ("ahead", "iat", json!(now + 300)),
        (
            "subject",
            "sub",
            json!("system:serviceaccount:reports:job2"),
        ),
        ("prefix", "sub", json!("system:serviceaccount:reports")),
        ("issuer", "iss", json!(other.url)),
        ("party", "azp", json!("unexpected")),
        ("token ID", "jti", json!(7)),
        (
            "recreated",
            "kubernetes.io",
            json!({"serviceaccount":{"uid":"uid-2"}}),
        ),
        ("no stable ID", "kubernetes.io", json!({})),
    ] {
        let mut claims = f.claims("uid-1");
        claims[field] = value;
        let bearer = f.issuer.sign(&claims, "issuer-key");
        let (status, body) = post_result(&f.a, EXCHANGE, &bearer, &f.request(name)).await;
        let detail = body["detail"].as_str().unwrap().to_owned();
        assert_eq!(
            detail.contains("token_age"),
            field == "iat",
            "{name}: {detail}"
        );
        results.push((name, status, body.get("token").is_none()));
    }
    let signed_by_other = other.sign(&f.claims("uid-1"), "issuer-key");
    for (name, bearer) in [
        ("signature", signed_by_other),
        ("unknown key", f.issuer.sign(&f.claims("uid-1"), "other")),
    ] {
        let (status, body) = post_result(&f.a, EXCHANGE, &bearer, &f.request(name)).await;
        assert_eq!(body["detail"], REFUSED, "{name}");
        results.push((name, status, body.get("token").is_none()));
    }
    assert!(
        results
            .iter()
            .all(|(_, status, empty)| *status == 401 && *empty),
        "{results:?}"
    );
    assert_eq!(f.refusals("workload_refused_changed").await, 3);
    for (field, value) in [
        ("tenant", json!("other")),
        ("application_id", json!("application-unknown")),
    ] {
        let mut request = f.request("elsewhere");
        request[field] = value;
        post(&f.a, EXCHANGE, &f.token("uid-1"), &request, 401).await;
    }
    post(&f.a, EXCHANGE, &f.token("uid-1"), &f.request("right"), 200).await;
}

#[tokio::test]
async fn workload_stops_with_its_binding_and_registration() {
    let Some(f) = Fixture::new(None, 1).await else {
        return;
    };
    let first = f.bind("bind", "uid-1").await;
    let issued = post(&f.a, EXCHANGE, &f.token("uid-1"), &f.request("one"), 200).await;

    // The workload was created again. Binding the new ID replaces the old one.
    let second = f.bind("rebind", "uid-2").await;
    assert_eq!(second["replaced"], first["workload_id"]);
    post(&f.b, EXCHANGE, &f.token("uid-1"), &f.request("old"), 401).await;
    post(&f.b, EXCHANGE, &f.token("uid-2"), &f.request("new"), 200).await;

    let state = |operation: &str, revision: i64, state: &str| {
        json!({"action":"set_state","application_id":f.app,"operation_id":operation,
            "revision":revision,"state":state})
    };
    post(&f.a, MANAGE, "admin", &state("s1", 1, "suspended"), 200).await;
    f.reveals_nothing("suspended", "uid-2").await;
    let paused = post(&f.b, EXCHANGE, &f.token("uid-2"), &f.request("paused"), 401).await;
    let slug = paused["type"].as_str().unwrap();
    assert!(slug.ends_with("application-suspended"), "{slug}");
    assert!(!f.usable(&f.b, &issued).await);
    post(&f.a, MANAGE, "admin", &state("s2", 2, "active"), 200).await;
    assert!(f.usable(&f.b, &issued).await);

    let unbind = json!({"action":"unbind_workload","application_id":f.app,
        "operation_id":"unbind","workload_id":second["workload_id"]});
    let stopped = native(&f.b, MANAGE, "admin", &unbind, 200).await;
    assert_eq!(post(&f.a, MANAGE, "admin", &unbind, 200).await, stopped);
    let gone = post(&f.a, EXCHANGE, &f.token("uid-2"), &f.request("gone"), 401).await;
    assert!(gone["type"].as_str().unwrap().ends_with("token-revoked"));
    f.reveals_nothing("unbound", "uid-2").await;
    // Like a revoked key, this ends new exchanges and not the issued token.
    assert!(f.usable(&f.b, &issued).await);

    f.bind("third", "uid-3").await;
    sqlx::query("UPDATE application_registrations SET expires_at=now()-interval '1 minute' WHERE tenant_id=$1")
        .bind(&f.tenant).execute(f.a.pg_pool().unwrap()).await.unwrap();
    let overdue = post(&f.a, EXCHANGE, &f.token("uid-3"), &f.request("late"), 401).await;
    assert!(overdue["type"].as_str().unwrap().ends_with("token-expired"));
    f.reveals_nothing("overdue", "uid-3").await;
    assert!(!f.usable(&f.a, &issued).await);
}

/// The record of used tokens is shared, so the limit holds for concurrent
/// requests on two replicas.
#[tokio::test]
async fn workload_token_issues_no_more_often_than_configured() {
    for limit in [1, 3, 5] {
        let Some(f) = Fixture::new(None, limit).await else {
            return;
        };
        f.bind("bind", "uid-1").await;
        let token = f.token("uid-1");
        let requests: Vec<_> = (0..8).map(|i| f.request(&format!("r{i}"))).collect();
        let replica = |i: usize| if i.is_multiple_of(2) { &f.a } else { &f.b };
        let call = |i: usize| post_result(replica(i), EXCHANGE, &token, &requests[i]);
        let results = tokio::join!(
            call(0),
            call(1),
            call(2),
            call(3),
            call(4),
            call(5),
            call(6),
            call(7)
        );
        let statuses = [
            results.0 .0,
            results.1 .0,
            results.2 .0,
            results.3 .0,
            results.4 .0,
            results.5 .0,
            results.6 .0,
            results.7 .0,
        ];
        let issued = statuses.iter().filter(|s| **s == 200).count();
        let refused = statuses.iter().filter(|s| **s == 401).count();
        assert_eq!((issued, refused), (limit as usize, 8 - limit as usize));
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM access_tokens WHERE tenant_id=$1")
                .bind(&f.tenant)
                .fetch_one(f.a.pg_pool().unwrap())
                .await
                .unwrap();
        assert_eq!(stored, i64::from(limit));
    }
}

#[tokio::test]
async fn workload_token_is_used_up_only_where_it_is_the_proof() {
    let Some(f) = Fixture::new(Some("user"), 1).await else {
        return;
    };
    f.bind("bind", "uid-1").await;
    let token = f.token("uid-1");
    let person = |name: &str| {
        let mut claims = f.issuer.claims(name);
        claims["groups"] = json!(["readers"]);
        let mut request = f.request(name);
        request["grant"] = json!({"rule_id":"people","purpose":"report",
            "identity_token":f.issuer.sign(&claims, "issuer-key")});
        request
    };
    // One application token serves several people in a row.
    let mut last = Value::Null;
    for name in ["alice", "bob", "carol"] {
        last = post(&f.a, EXCHANGE, &token, &person(name), 200).await;
        assert_eq!(last["subject"], name);
    }
    // The proof of the person is still accepted only once.
    let dora = person("dora");
    post(&f.b, EXCHANGE, &token, &dora, 200).await;
    let mut again = dora;
    again["operation_id"] = json!("dora-2");
    post(&f.b, EXCHANGE, &token, &again, 401).await;
    // A person's token does not take the place of the application's.
    let alone = person("erin");
    let proof = alone["grant"]["identity_token"]
        .as_str()
        .unwrap()
        .to_owned();
    post(&f.b, EXCHANGE, &proof, &alone, 401).await;

    let command = |action: &str| json!({"action":action,"tenant":f.tenant,"application_id":f.app});
    let list = post(&f.b, GRANTS, &token, &command("list"), 200).await;
    assert_eq!(list["grants"].as_array().unwrap().len(), 4);
    let mut receipt = command("receipt");
    receipt["operation_id"] = json!("carol");
    native(&f.a, GRANTS, &token, &receipt, 200).await;
    let mut revoke = command("revoke");
    revoke["operation_id"] = json!("stop");
    revoke["jti"] = last["jti"].clone();
    post(&f.a, GRANTS, &token, &revoke, 200).await;
    assert!(!f.usable(&f.b, &last).await);

    let Some(f) = Fixture::new(Some("service"), 1).await else {
        return;
    };
    f.bind("bind", "uid-1").await;
    let token = f.token("uid-1");
    let nightly = |operation: &str| {
        let mut request = f.request(operation);
        request["grant"] = json!({"rule_id":"nightly","purpose":"report"});
        request
    };
    let issued = post(&f.a, EXCHANGE, &token, &nightly("one"), 200).await;
    assert_eq!(issued["subject"], "report-job");
    post(&f.b, EXCHANGE, &token, &nightly("two"), 401).await;
}

#[tokio::test]
async fn workload_exchange_needs_the_issuer_and_the_current_policy() {
    let Some(mut f) = Fixture::new(None, 1).await else {
        return;
    };
    f.bind("bind", "uid-1").await;
    let issued = post(&f.a, EXCHANGE, &f.token("uid-1"), &f.request("one"), 200).await;

    // A replica with a newer revision is active. The older one must not issue.
    let next = AppState::new(f.a.config.clone()).await.unwrap();
    let mut policy = f.policy.clone();
    policy[0]["revision"] = json!(2);
    policy[0]["workloads"][0]["max_age_secs"] = json!(1200);
    install(&next, &policy).await.unwrap();
    post(&f.a, EXCHANGE, &f.token("uid-1"), &f.request("stale"), 403).await;
    post(&next, EXCHANGE, &f.token("uid-1"), &f.request("two"), 200).await;

    // A request that fails after the token was counted does not use it up.
    let uses = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(sum(uses),0)::bigint FROM application_workload_proofs WHERE tenant_id=$1",
        )
        .bind(&f.tenant)
        .fetch_one(f.a.pg_pool().unwrap())
        .await
        .unwrap()
    };
    let before = uses().await;
    let mut config = f.a.config.clone();
    config.token_keys = Default::default();
    let unsigned = AppState::new(config).await.unwrap();
    install(&unsigned, &policy).await.unwrap();
    let token = f.token("uid-1");
    post(&unsigned, EXCHANGE, &token, &f.request("no-key"), 400).await;
    assert_eq!(uses().await, before);
    post(&next, EXCHANGE, &token, &f.request("no-key"), 200).await;
    assert_eq!(uses().await, before + 1);

    // A longer age does not make a used token new.
    let longer = AppState::new(f.a.config.clone()).await.unwrap();
    policy[0]["revision"] = json!(3);
    policy[0]["workloads"][0]["max_age_secs"] = json!(3600);
    install(&longer, &policy).await.unwrap();
    let used = post(&longer, EXCHANGE, &token, &f.request("longer"), 401).await;
    assert!(used["detail"].as_str().unwrap().contains("already used"));

    // Without the issuer nothing new is issued. The issued token still works.
    let token = f.token("uid-1");
    f.issuer = Issuer::start().await;
    let late = AppState::new(f.a.config.clone()).await.unwrap();
    install(&late, &policy).await.unwrap();
    let down = post(&late, EXCHANGE, &token, &f.request("three"), 503).await;
    let slug = down["type"].as_str().unwrap();
    assert!(slug.ends_with("issuer-keys-unavailable"), "{slug}");
    assert!(f.usable(&late, &issued).await);
}

#[tokio::test]
async fn workload_binding_is_exact_and_unique() {
    let Some(f) = Fixture::new(None, 1).await else {
        return;
    };
    for (name, subject, stable_id, party, seconds) in [
        ("pattern", "system:serviceaccount:reports:*", "uid", None, 0),
        ("reused name", JOB, JOB, None, 0),
        (
            "reused role",
            "arn:aws:iam::1:role/a",
            "arn:aws:iam::1:role/a",
            None,
            0,
        ),
        ("empty", "", "uid", None, 0),
        ("blank party", "job", "job", Some(" "), 0),
        ("after review", "job", "job", None, 7200),
    ] {
        let mut request = f.binding(name, subject, stable_id);
        if let Some(party) = party {
            request["workload"]["authorized_party"] = json!(party);
        }
        request["workload"]["expires_at"] = json!(future() - 60 + seconds);
        let (status, _) = post_result(&f.a, MANAGE, "admin", &request).await;
        assert_eq!(status, 400, "{name}");
    }
    let binding = f.binding("no-role", "job", "job");
    post(&f.a, MANAGE, "reader", &binding, 403).await;
    post(&f.a, MANAGE, "other", &binding, 404).await;

    f.bind("one", "uid-1").await;
    let second = f.register("second", None).await;
    let mut taken = f.binding("taken", JOB, "uid-1");
    taken["application_id"] = json!(second);
    let refused = post(&f.a, MANAGE, "admin", &taken, 400).await;
    assert!(refused["detail"]
        .as_str()
        .unwrap()
        .contains("another application"));
    post(
        &f.a,
        MANAGE,
        "admin",
        &f.binding("two", "job-2", "job-2"),
        200,
    )
    .await;
    post(
        &f.a,
        MANAGE,
        "admin",
        &f.binding("three", "job-3", "job-3"),
        400,
    )
    .await;
    // Two requests for the same identity at the same time: one of them counts.
    let (mut x, mut y) = (
        f.binding("x", "job-4", "job-4"),
        f.binding("y", "job-4", "job-4"),
    );
    x["application_id"] = json!(f.register("third", None).await);
    y["application_id"] = json!(f.register("fourth", None).await);
    let (x, y) = tokio::join!(
        post_result(&f.a, MANAGE, "admin", &x),
        post_result(&f.b, MANAGE, "admin", &y)
    );
    let loser = if x.0 == 400 { &x.1 } else { &y.1 };
    assert!(loser["detail"]
        .as_str()
        .unwrap()
        .contains("another application"));
    let mut statuses = [x.0, y.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 400]);
}

#[test]
fn workload_settings_are_checked_at_the_start() {
    let base = json!([{"tenant":"example","revision":1,"rules":[],"workloads":[{
        "issuer":"https://issuer.example","audience":"munarium/a","stable_id":"sub"}]}]);
    assert!(load(&base).is_ok());
    for (field, value) in [
        ("stable_id", json!("name")),
        (
            "stable_id",
            json!("/https:~1~1sts.amazonaws.com~1/request_tags/id"),
        ),
        ("max_age_secs", json!(3601)),
        ("max_age_secs", json!(59)),
        ("uses_per_token", json!(0)),
        ("uses_per_token", json!(6)),
        ("audience", json!("")),
        ("issuer", json!("not a URL")),
        ("subject", json!("job-*")),
    ] {
        let mut policy = base.clone();
        policy[0]["workloads"][0][field] = value;
        assert!(load(&policy).is_err(), "{field}");
    }
    let mut twice = base.clone();
    twice[0]["workloads"] = json!([base[0]["workloads"][0], base[0]["workloads"][0]]);
    assert!(load(&twice).is_err());
    let mut people = base.clone();
    people[0]["rules"] = json!([{"id":"people","application_id":"application-1","purpose":"report",
        "scopes":["query"],"access_level":1,"compartments":[],"runbooks":[],"max_ttl_secs":60,
        "principal":{"kind":"user","issuer":"https://issuer.example","audience":"munarium/a","subject":"a"}}]);
    let error = load(&people).err().unwrap();
    assert!(error.contains("for people and for workloads"), "{error}");
    people[0]["rules"][0]["principal"]["audience"] = json!("munarium/people");
    assert!(load(&people).is_ok());
}

/// An existing file keeps its digest, and an audience for another
/// installation is refused before anything is stored.
#[tokio::test]
async fn workload_settings_bind_the_installation() {
    let Some(f) = Fixture::new(None, 1).await else {
        return;
    };
    let digest = |tenant: String| {
        let db = f.a.pg_pool().unwrap();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT digest FROM application_grant_policies WHERE tenant_id=$1",
            )
            .bind(tenant)
            .fetch_optional(db)
            .await
            .unwrap()
        }
    };
    let plain = format!("{}-plain", f.tenant);
    let policy = json!([{"tenant":plain,"revision":1,"rules":[]}]);
    load(&policy)
        .unwrap()
        .activate(f.a.pg_pool().unwrap())
        .await
        .unwrap();
    assert_eq!(digest(plain).await, Some(crate::state::request_hash(b"[]")));

    let elsewhere = format!("{}-elsewhere", f.tenant);
    let mut policy = f.policy.clone();
    policy[0]["tenant"] = json!(elsewhere);
    policy[0]["workloads"][0]["audience"] = json!(format!("munarium/{}", uuid::Uuid::new_v4()));
    let error = load(&policy)
        .unwrap()
        .activate(f.a.pg_pool().unwrap())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("installation ID"), "{error}");
    assert_eq!(digest(elsewhere).await, None);
}
