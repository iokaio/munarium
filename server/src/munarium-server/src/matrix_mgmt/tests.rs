// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::dashboard::{ConsoleRole, Operator};
use crate::state::TenantCtx;
use crate::test_support::certs::RunPki;
use crate::test_support::stubs::{Reply, Seen, Stub, Transport};
use serde_json::{json, Value};
use std::io::Write;

const SERVICE: &str = "fixture-service-credential";
const OPERATOR: &str = "fixture-verified-operator-credential";
const TYPED: &str = "fixture-typed-action-credential";
const ID: &str = "console-action-7";
const REQUEST_ID: &str = "x-munarium-request-id";

fn version() -> Value {
    let mut version: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/matrix-management/version.json"
    ))
    .unwrap();
    let caps = version["capabilities"].as_array_mut().unwrap();
    caps.push(json!(TENANT_GUARD));
    caps.push(json!(CONDITIONAL_DECISIONS));
    version
}

fn who() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/matrix-management/whoami.json"
    ))
    .unwrap()
}

fn admin(proxy: bool) -> AdminCtx {
    AdminCtx {
        tenant: TenantCtx {
            tenant_id: "tenant-a".into(),
            role: crate::config::ServerRole::Mgmt,
            disabled_mode: false,
        },
        view_only: false,
        csrf: String::new(),
        binding: String::new(),
        session: Some("session-a".into()),
        bootstrap: false,
        instance: "test".into(),
        store: "memory",
        operator: proxy.then(|| Operator {
            issuer: "https://issuer.example.invalid".into(),
            subject: "operator-a".into(),
            display: "Operator A".into(),
            role: ConsoleRole::Mgmt,
            sign_in: SignInKind::Proxy,
        }),
        operator_token: proxy.then(|| Secret::new(OPERATOR.into())),
    }
}

fn header<'a>(request: &'a Seen, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

struct Fixture {
    pki: RunPki,
    policy: OutboundPolicy,
    service: tempfile::NamedTempFile,
}

impl Fixture {
    fn new() -> Self {
        let pki = RunPki::generate();
        let policy = OutboundPolicy::required()
            .with_bundle_pem(pki.ca_pem().as_bytes())
            .unwrap();
        let mut service = tempfile::NamedTempFile::new().unwrap();
        service.write_all(SERVICE.as_bytes()).unwrap();
        Self {
            pki,
            policy,
            service,
        }
    }

    fn client(&self, stub: &Stub) -> Client {
        self.split_client(stub, None)
    }

    fn split_client(&self, control: &Stub, query: Option<&Stub>) -> Client {
        Client::new(
            crate::body_budget::Budget::new(None, None).unwrap(),
            Settings {
                control_url: Some(Url::parse(&control.url()).unwrap()),
                token_ref: Some(format!("file:{}", self.service.path().display())),
                shared_disabled: false,
            },
            query.map(Stub::url).as_deref(),
            &self.policy,
        )
        .unwrap()
        .unwrap()
    }

    async fn matrix(&self) -> Stub {
        let stub = Stub::start(&self.pki, Transport::Tls).await;
        stub.set("GET", "/version", Reply::Json(200, version()));
        stub.set("GET", "/v1/whoami", Reply::Json(200, who()));
        stub
    }
}

#[test]
fn control_url_requires_explicit_plaintext_opt_out() {
    let lookup = |key: &str| (key == CONTROL_URL).then(|| "http://127.0.0.1:8080".into());
    assert!(Settings::from_lookup(&OutboundPolicy::required(), lookup)
        .unwrap_err()
        .contains("MUNARIUM_OUTBOUND_TLS"));
    assert!(Settings::from_lookup(&OutboundPolicy::plaintext_allowed(), lookup).is_ok());
}

#[tokio::test]
async fn discovers_once_and_keeps_data_uncached() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(true);
    stub.set(
        "GET",
        "/v1/reports/queues",
        Reply::Json(200, json!({"queues": []})),
    );
    assert!(client
        .queues(&admin, ID, &[])
        .await
        .unwrap()
        .queues
        .is_empty());
    assert!(client
        .queues(&admin, ID, &[])
        .await
        .unwrap()
        .queues
        .is_empty());
    let seen = stub.seen();
    assert_eq!(
        seen.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        [
            "/version",
            "/v1/whoami",
            "/v1/reports/queues",
            "/v1/reports/queues"
        ]
    );
    assert!(seen.iter().all(|r| header(r, REQUEST_ID) == Some(ID)));
    assert_eq!(header(&seen[0], AUTHORIZATION.as_str()), None);
    for request in &seen[1..] {
        assert_eq!(
            header(request, AUTHORIZATION.as_str()),
            Some(format!("Bearer {SERVICE}").as_str())
        );
        assert_eq!(header(request, OPERATOR_TOKEN), Some(OPERATOR));
        assert_eq!(header(request, CONSOLE_SESSION), None);
    }
    let mut cache = client.control.version.lock().await;
    cache.as_mut().unwrap().0 -= TTL;
    drop(cache);
    for (time, _) in client.control.identities.lock().unwrap().values_mut() {
        *time -= TTL;
    }
    client.whoami(&admin, ID).await.unwrap();
    assert_eq!(stub.seen().len(), 6);
}

#[tokio::test]
async fn old_matrix_and_missing_capabilities_receive_no_further_call() {
    let f = Fixture::new();
    for old in [true, false] {
        let stub = f.matrix().await;
        let mut v = version();
        if old {
            v["version"] = json!("1.5.3");
            v.as_object_mut().unwrap().remove("capabilities");
        } else {
            v["capabilities"] = json!(["operator-identity"]);
        }
        stub.set("GET", "/version", Reply::Json(200, v));
        let client = f.client(&stub);
        let admin = admin(true);
        assert!(matches!(
            client.queues(&admin, ID, &[]).await,
            Err(Error::NotSupported { .. })
        ));
        let action = client.introspect(&admin, ID, "example", true, None).await;
        if old {
            assert!(matches!(action, Err(Error::NotSupported { .. })));
        } else {
            assert!(
                matches!(action, Err(Error::Refused { code, .. }) if code == "matrix_capability_missing")
            );
        }
        assert_eq!(stub.seen().len(), 1);
        assert!(!stub.saw_value(SERVICE));
        assert!(!stub.saw_value(OPERATOR));
    }
}

#[tokio::test]
async fn identity_mismatch_aborts_reads_and_writes() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(true);
    let mut identity = who();
    identity["tenant"] = json!("tenant-b");
    stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
    assert!(
        matches!(client.queues(&admin, ID, &[]).await, Err(Error::Refused { code, .. }) if code == "operator_tenant_mismatch")
    );
    assert!(
        matches!(client.sync(&admin, ID, "example", None).await, Err(Error::Refused { code, .. }) if code == "operator_tenant_mismatch")
    );
    assert_eq!(
        stub.seen().iter().filter(|r| r.path != "/version").count(),
        2
    );
    assert!(stub
        .seen()
        .iter()
        .all(|r| matches!(r.path.as_str(), "/version" | "/v1/whoami")));
}

#[tokio::test]
async fn stale_proxy_and_view_role_never_fall_back_to_shared_credentials() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let mut admin = admin(true);
    admin.operator_token = None;
    let typed = Secret::new(TYPED.into());
    assert!(matches!(
        client.sync(&admin, ID, "example", Some(&typed)).await,
        Err(Error::StaleSignIn)
    ));
    admin.operator.as_mut().unwrap().role = ConsoleRole::View;
    assert!(
        matches!(client.sync(&admin, ID, "example", Some(&typed)).await,
        Err(Error::Refused { code, .. }) if code == "console-read-only")
    );
    assert!(stub.seen().is_empty());
    assert!(!stub.saw_value(SERVICE));
    assert!(!stub.saw_value(TYPED));
}

#[tokio::test]
async fn shared_write_uses_only_the_typed_credential_and_requires_rw() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(false);
    let typed = Secret::new(TYPED.into());
    stub.set(
        "POST",
        "/v1/datasources/example/sync",
        Reply::Json(
            403,
            json!({
                "type": "https://munarium.ioka.io/problems/matrix/forbidden",
                "detail": format!("Refused {TYPED}"),
            }),
        ),
    );
    assert!(
        matches!(client.sync(&admin, ID, "example", Some(&typed)).await,
        Err(Error::Refused { code, message, from_matrix: true, .. })
        if code == "forbidden" && message == "Refused [redacted]")
    );
    stub.set(
        "POST",
        "/v1/datasources/example/sync",
        Reply::Json(
            200,
            json!({"accepted":1,"jobs":["job-1"],"detail":"queued"}),
        ),
    );
    assert_eq!(
        client
            .sync(&admin, ID, "example", Some(&typed))
            .await
            .unwrap()
            .jobs,
        ["job-1"]
    );
    let seen = stub.seen();
    assert!(!seen.iter().any(|request| request.path == "/v1/whoami"));
    let writes: Vec<_> = seen
        .iter()
        .filter(|request| request.method == "POST")
        .collect();
    assert_eq!(writes.len(), 2);
    for request in writes {
        assert_eq!(
            header(request, AUTHORIZATION.as_str()),
            Some(format!("Bearer {TYPED}").as_str())
        );
        assert_eq!(header(request, EXPECTED_TENANT), Some("tenant-a"));
        assert_eq!(header(request, CONSOLE_SESSION), Some("session-a"));
        assert_eq!(header(request, OPERATOR_TOKEN), None);
    }
    assert!(!stub.saw_value(SERVICE));
}

#[tokio::test]
async fn a_shared_action_requires_the_expected_tenant_capability() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let mut advertised = version();
    advertised["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|capability| capability != TENANT_GUARD);
    stub.set("GET", "/version", Reply::Json(200, advertised));
    stub.set(
        "POST",
        "/v1/datasources/example/sync",
        Reply::Json(
            200,
            json!({"accepted":1,"jobs":["wrong-tenant-job"],"detail":"queued"}),
        ),
    );
    let typed = Secret::new(TYPED.into());
    let result = f
        .client(&stub)
        .sync(&admin(false), ID, "example", Some(&typed))
        .await;
    assert!(
        matches!(result, Err(Error::Refused { code, .. }) if code == "matrix_capability_missing")
    );
    assert!(stub.seen().iter().all(|request| request.path == "/version"));
    assert!(!stub.saw_value(TYPED));
}

#[tokio::test]
async fn document_administration_requires_mgmt_for_proxy_operators() {
    let proxy = true;
    {
        let f = Fixture::new();
        let stub = f.matrix().await;
        let admin = admin(proxy);
        let typed = Secret::new(TYPED.into());
        let token = (!proxy).then_some(&typed);
        let mut identity = who();
        identity["operator"] = json!(proxy);
        identity["roles"] = json!(["rw"]);
        stub.set("GET", "/v1/whoami", Reply::Json(200, identity.clone()));
        let client = f.client(&stub);
        for error in [
            client
                .reset_pass(&admin, ID, "docs", None, token)
                .await
                .unwrap_err(),
            client
                .acknowledge_denial(&admin, ID, "ddn-1", token)
                .await
                .unwrap_err(),
        ] {
            assert!(
                matches!(error, Error::Refused { from_matrix: false, code, message, .. }
                if code == "forbidden" && message.contains("mgmt role"))
            );
        }
        assert!(stub.seen().iter().all(|call| call.method == "GET"));

        identity["roles"] = json!(["mgmt"]);
        stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
        stub.set(
            "POST",
            "/v1/document-sources/docs/reset-pass",
            Reply::Json(200, json!({"assetRef":"docs@1","reset":true})),
        );
        stub.set(
            "POST",
            "/v1/document-denials/ddn-1/acknowledge",
            Reply::Json(200, json!({"id":"ddn-1","acknowledged":true})),
        );
        // A fresh client represents a new proxy session after changing the role.
        let client = f.client(&stub);
        assert!(
            client
                .reset_pass(&admin, ID, "docs", None, token)
                .await
                .unwrap()
                .reset
        );
        assert!(
            client
                .acknowledge_denial(&admin, ID, "ddn-1", token)
                .await
                .unwrap()
                .acknowledged
        );
        let writes: Vec<_> = stub
            .seen()
            .into_iter()
            .filter(|call| call.method == "POST")
            .collect();
        assert_eq!(writes.len(), 2);
        let bearer = format!("Bearer {}", if proxy { SERVICE } else { TYPED });
        for call in &writes {
            assert_eq!(header(call, AUTHORIZATION.as_str()), Some(bearer.as_str()));
            assert_eq!(header(call, OPERATOR_TOKEN), proxy.then_some(OPERATOR));
        }
    }
}

#[tokio::test]
async fn asset_apply_refuses_matrix_without_conditional_review_support() {
    for missing in [CONDITIONAL_DECISIONS, DECISION_ID_CORRELATION] {
        let f = Fixture::new();
        let stub = f.matrix().await;
        let mut partial_version = version();
        let capabilities = partial_version["capabilities"].as_array_mut().unwrap();
        capabilities.push(json!(DECISION_ID_CORRELATION));
        capabilities.retain(|capability| capability.as_str() != Some(missing));
        stub.set("GET", "/version", Reply::Json(200, partial_version));
        let client = f.client(&stub);
        let typed = Secret::new(TYPED.into());
        let result = client
            .apply(
                &admin(false),
                ID,
                "{}".into(),
                AssetApplyReview {
                    decision_id: "fixture-decision",
                    reason: "Approved fixture",
                    latest: None,
                },
                Some(&typed),
            )
            .await;
        assert!(matches!(
            result,
            Err(Error::Refused { from_matrix: false, ref code, .. }) if code == "matrix_capability_missing"
        ));
        assert!(!stub.seen().iter().any(|call| call.method == "POST"));
    }
}

#[tokio::test]
async fn other_actions_enforce_the_catalogue_and_decisions_use_the_console_request_id() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let mut conditional_version = version();
    conditional_version["capabilities"]
        .as_array_mut()
        .unwrap()
        .extend([json!(CONDITIONAL_DECISIONS), json!(DECISION_ID_CORRELATION)]);
    stub.set("GET", "/version", Reply::Json(200, conditional_version));
    let client = f.client(&stub);
    let mut admin = admin(true);
    // Each test case installs a new role, so bypass the per-session identity cache.
    admin.session = None;
    let token = None;
    let decision = DecisionRequest {
        decision_id: "review-ticket-42".into(),
        reason: None,
        expected_promotion: None,
    };
    let promotion = PromoteRequest {
        decision_id: decision.decision_id.clone(),
        reason: None,
        expected_run: None,
    };
    stub.set_fallback(Reply::Json(
        403,
        json!({
            "type": "https://munarium.ioka.io/problems/matrix/forbidden",
            "detail": "the request reached Matrix"
        }),
    ));
    stub.set(
        "POST",
        "/v1/assets/validate",
        Reply::Json(200, json!({"valid": true})),
    );
    for role in ["mgmt", "ro", "rw"] {
        let mut identity = who();
        identity["operator"] = json!(true);
        identity["roles"] = json!([role]);
        stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
        let before = stub.seen().len();
        let results = [
            client.probe(&admin, ID, "source", token).await.map(|_| ()),
            client.sync(&admin, ID, "source", token).await.map(|_| ()),
            client
                .document_sync(&admin, ID, "docs", token)
                .await
                .map(|_| ()),
            client
                .mapping_run(&admin, ID, "mapping", token)
                .await
                .map(|_| ()),
            client
                .introspect(&admin, ID, "source", false, token)
                .await
                .map(|_| ()),
            client
                .introspect(&admin, ID, "source", true, token)
                .await
                .map(|_| ()),
            client
                .verify(&admin, ID, VerificationKind::Contract, "asset", token)
                .await
                .map(|_| ()),
            client
                .verify(&admin, ID, VerificationKind::MetricView, "asset", token)
                .await
                .map(|_| ()),
            client
                .verify(&admin, ID, VerificationKind::DataView, "asset", token)
                .await
                .map(|_| ()),
            client
                .apply(
                    &admin,
                    ID,
                    "{}".into(),
                    AssetApplyReview {
                        decision_id: "fixture-decision",
                        reason: "Approved fixture",
                        latest: None,
                    },
                    token,
                )
                .await
                .map(|_| ()),
            client
                .promote(&admin, ID, "mapping", &promotion, token)
                .await
                .map(|_| ()),
            client
                .demote(&admin, ID, "mapping", &decision, token)
                .await
                .map(|_| ()),
            client
                .rollback(&admin, ID, "mapping", &decision, token)
                .await
                .map(|_| ()),
        ];
        let seen = stub.seen();
        let posts: Vec<_> = seen[before..]
            .iter()
            .filter(|request| request.method == "POST")
            .collect();
        if role == "rw" {
            assert_eq!(posts.len(), results.len());
            let apply = posts.iter().find(|r| r.path == "/v1/assets").unwrap();
            assert_eq!(header(apply, REQUEST_ID), Some(ID));
            assert_eq!(header(apply, DECISION_ID), Some("fixture-decision"));
            assert_eq!(header(apply, EXPECTED_ASSET_VERSION), Some("absent"));

            for action in ["promote", "demote", "rollback"] {
                let path = format!("/v1/mappings/mapping/{action}");
                let request = posts.iter().find(|r| r.path == path).unwrap();
                assert_eq!(header(request, REQUEST_ID), Some(ID), "{action}");
            }
        } else {
            assert!(posts.is_empty(), "unexpected posts for {role}: {posts:?}");
        }
        for (index, result) in results.into_iter().enumerate() {
            assert!(
                matches!(&result, Err(Error::Refused { from_matrix, code, message, .. })
                if *from_matrix == (role == "rw")
                && code == "forbidden"
                && if role == "rw" { message == "the request reached Matrix" } else { message.contains("rw role") }),
                "role {role}, action {index}: {result:?}"
            );
        }
        assert!(
            client
                .validate(&admin, ID, "{}".into())
                .await
                .unwrap()
                .valid
        );
    }
}

#[tokio::test]
async fn missing_shared_token_prompt_names_the_action_role() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(false);
    let mgmt = client
        .reset_pass(&admin, ID, "docs", None, None)
        .await
        .unwrap_err();
    let rw = client.sync(&admin, ID, "source", None).await.unwrap_err();
    for (error, expected) in [(mgmt, "mgmt"), (rw, "rw")] {
        assert!(matches!(error, Error::Refused { code, message, .. }
            if code == "matrix-write-token-required" && message.contains(&format!("Matrix {expected} token"))));
    }
    assert!(stub.seen().iter().all(|request| request.path == "/version"));
}

#[tokio::test]
async fn matrix_auth_disabled_requires_server_auth_disabled() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let mut admin = admin(false);
    let mut identity = who();
    identity["operator"] = json!(false);
    identity["auth_disabled"] = json!(true);
    stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
    assert!(matches!(client.whoami(&admin, ID).await,
        Err(Error::Refused { from_matrix: false, code, .. }) if code == "matrix_identity_mismatch"));
    admin.tenant.disabled_mode = true;
    assert!(client.whoami(&admin, ID).await.unwrap().auth_disabled);
    // The cache must preserve the same check when a Server auth context changes.
    admin.tenant.disabled_mode = false;
    assert!(matches!(client.whoami(&admin, ID).await,
        Err(Error::Refused { from_matrix: false, code, .. }) if code == "matrix_identity_mismatch"));
    assert_eq!(
        stub.seen()
            .iter()
            .filter(|request| request.path == "/v1/whoami")
            .count(),
        2
    );
}

#[tokio::test]
async fn tls_failures_do_not_send_either_credential_or_retry_plaintext() {
    let f = Fixture::new();
    for (transport, expected) in [
        (Transport::UntrustedCertificate, TlsReason::NotTrusted),
        (Transport::NameMismatch, TlsReason::NameMismatch),
        (Transport::Expired, TlsReason::Expired),
        (Transport::NotYetValid, TlsReason::NotYetValid),
        (Transport::PlaintextBehindHttps, TlsReason::HandshakeFailed),
    ] {
        let stub = Stub::start(&f.pki, transport).await;
        let client = f.client(&stub);
        // Exercise the credentialed call itself. Discovery would otherwise
        // fail first without attempting to send either credential.
        *client.control.version.lock().await =
            Some((Instant::now(), serde_json::from_value(version()).unwrap()));
        assert!(
            matches!(client.whoami(&admin(true), ID).await,
            Err(Error::Unreachable { tls: Some(reason), .. }) if reason == expected),
            "{transport:?}"
        );
        assert_eq!(stub.connections(), 1, "{transport:?}");
        assert!(stub.seen().is_empty(), "{transport:?}");
        assert!(!stub.saw_value(SERVICE));
        assert!(!stub.saw_value(OPERATOR));
    }
}

#[tokio::test]
async fn redirect_from_an_authenticated_route_never_forwards_headers() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let other = f.matrix().await;
    stub.set(
        "GET",
        "/v1/reports/queues",
        Reply::Redirect(format!("{}/elsewhere", other.url())),
    );
    let client = f.client(&stub);
    assert!(matches!(
        client.queues(&admin(true), ID, &[]).await,
        Err(Error::Failed { .. })
    ));
    assert!(stub.saw_value(OPERATOR));
    assert_eq!(other.connections(), 0);
    assert!(!other.saw_value(OPERATOR));
    assert!(!other.saw_value(SERVICE));
}

#[tokio::test]
async fn verifies_on_query_role_and_keeps_reads_on_control_role() {
    let f = Fixture::new();
    let control = f.matrix().await;
    let query = f.matrix().await;
    let mut control_version = version();
    control_version["role"] = json!("control");
    control.set("GET", "/version", Reply::Json(200, control_version));
    let mut query_version = version();
    query_version["role"] = json!("query");
    query_version["capabilities"] = json!(["operator-identity"]);
    query.set("GET", "/version", Reply::Json(200, query_version));
    query.set(
        "POST",
        "/v1/contracts/example/verify",
        Reply::Json(
            200,
            json!({"contract": "example", "passed": 1, "failed": 0}),
        ),
    );
    let client = f.split_client(&control, Some(&query));
    assert_eq!(
        client
            .whoami(&admin(true), ID)
            .await
            .unwrap()
            .subject
            .as_deref(),
        Some("operator-a")
    );
    assert_eq!(
        client
            .verify(
                &admin(true),
                ID,
                VerificationKind::Contract,
                "example",
                None
            )
            .await
            .unwrap()
            .passed,
        1
    );
    assert_eq!(control.seen().len(), 2);
    assert_eq!(
        query.seen().last().unwrap().path,
        "/v1/contracts/example/verify"
    );
}

#[tokio::test]
async fn distinguishes_refused_unreachable_failed_and_oversize_responses() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(true);
    let path = "/v1/reports/queues";
    let problem = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/matrix-management/refusal.json"
    ))
    .unwrap();
    stub.set("GET", path, Reply::Json(422, problem));
    assert!(
        matches!(client.queues(&admin, ID, &[]).await, Err(Error::Refused { code, class: Some(class), seen_as: Some(_), .. })
        if code == "source_unavailable" && class == "unavailable")
    );
    for status in [401, 403] {
        stub.set("GET", path, Reply::Json(status, json!({})));
        assert!(matches!(
            client.queues(&admin, ID, &[]).await,
            Err(Error::Refused { .. })
        ));
    }
    for status in [502, 503, 504] {
        stub.set("GET", path, Reply::Json(status, json!({})));
        assert!(matches!(
            client.queues(&admin, ID, &[]).await,
            Err(Error::Unreachable {
                last_good: Some(_),
                ..
            })
        ));
    }
    for (status, body) in [
        (500, json!({"detail":"storage details"})),
        (200, json!([])),
        (200, json!("X".repeat(MAX_BODY))),
    ] {
        stub.set("GET", path, Reply::Json(status, body));
        assert!(matches!(
            client.queues(&admin, ID, &[]).await,
            Err(Error::Failed { .. })
        ));
    }
}

#[tokio::test]
async fn deadlines_leave_write_outcome_unknown_without_resubmitting() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    let admin = admin(true);
    assert_eq!(
        (READ.as_secs(), WRITE.as_secs(), LONG_ACTION.as_secs()),
        (5, 30, 60)
    );
    client.whoami(&admin, ID).await.unwrap();
    for (method, write, limit) in [
        (MethodKind::Get, false, READ),
        (MethodKind::Post, true, WRITE),
        (MethodKind::Post, true, LONG_ACTION),
    ] {
        let path = match limit.as_secs() {
            5 => "/v1/jobs",
            30 => "/v1/datasources/example/sync",
            _ => "/v1/datasources/example/probe",
        };
        let verb = if write { "POST" } else { "GET" };
        stub.set(verb, path, Reply::Hang);
        let op = Operation {
            path,
            plane: Plane::Control,
            feature: None,
            method,
            timeout: limit / 100,
        };
        let result = client
            .perform(
                Call::new(op),
                &admin,
                ID,
                write.then_some(ActionRole::Rw),
                None,
            )
            .await;
        assert!(
            matches!(result, Err(Error::Unreachable { request_id, outcome_unknown, .. }) if request_id == ID && outcome_unknown == write)
        );
        assert_eq!(
            stub.seen()
                .iter()
                .filter(|r| r.path == path && r.method == verb)
                .count(),
            1
        );
    }
    let fresh = f.client(&stub);
    stub.set("GET", "/version", Reply::Hang);
    assert!(matches!(
        fresh.overview_version(ID).await,
        Err(Error::Unreachable { .. })
    ));
}

#[tokio::test]
async fn journal_request_lookup_is_capability_gated_and_rejects_unfiltered_rows() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let admin = admin(true);
    let filters = JournalFilters {
        kind: None,
        source: None,
        asset: None,
        refusals: false,
        from: None,
        to: None,
        request_id: Some(ID),
        cursor: None,
    };
    let old = f.client(&stub);
    assert!(matches!(
        old.journal(&admin, ID, &filters).await,
        Err(Error::NotSupported {
            feature: "journal-filters",
            ..
        })
    ));
    assert_eq!(stub.seen().len(), 1);
    let new = f.client(&stub);
    let mut v = version();
    v["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("journal-filters"));
    stub.set("GET", "/version", Reply::Json(200, v));
    stub.set("GET", "/v1/journal", Reply::Json(200, json!({"entries": [{
        "id":"row-1","tenant":"tenant-a","kind":"probe","outcome":"ok","created_at":"2026-01-01",
        "request_id":"different-request"
    }]})));
    assert!(matches!(
        new.journal(&admin, ID, &filters).await,
        Err(Error::Failed { .. })
    ));
}

#[tokio::test]
async fn connection_deadline_covers_the_tls_handshake() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stall = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let client = Client::new(
        crate::body_budget::Budget::new(None, None).unwrap(),
        Settings::default(),
        Some(&format!("https://{addr}")),
        &OutboundPolicy::required(),
    )
    .unwrap()
    .unwrap();
    let started = Instant::now();
    let result = client.version(ID).await;
    stall.abort();
    assert!(matches!(result, Err(Error::Unreachable { .. })));
    assert!(
        started.elapsed() < READ,
        "the connection timed out before the read deadline"
    );
}

#[tokio::test]
async fn shared_read_uses_service_credential_and_disabled_mode_refuses_write() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let mut client = f.client(&stub);
    let mut identity = who();
    identity["operator"] = json!(false);
    identity["roles"] = json!(["mgmt"]);
    stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
    let admin = admin(false);
    assert_eq!(client.whoami(&admin, ID).await.unwrap().roles, ["mgmt"]);
    assert!(stub.saw_value(SERVICE));
    assert!(!stub.saw_value(OPERATOR));
    client.settings.shared_disabled = true;
    let typed = Secret::new(TYPED.into());
    assert!(
        matches!(client.sync(&admin, ID, "example", Some(&typed)).await,
        Err(Error::Refused { code, .. }) if code == "matrix-shared-disabled")
    );
    assert!(stub.seen().iter().all(|call| call.method == "GET"));
    assert!(!stub.saw_value(TYPED));
}

#[tokio::test]
async fn readiness_uses_public_status_without_leaving_discovery_on_old_matrix() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    stub.set("GET", "/readyz", Reply::Json(200, json!({"ok": true})));
    assert!(f.client(&stub).readiness(ID).await.unwrap().ok);
    assert_eq!(stub.seen().last().unwrap().path, "/readyz");
    assert!(!stub.saw_value(SERVICE));
    assert!(!stub.saw_value(OPERATOR));
    let mut v = version();
    v.as_object_mut().unwrap().remove("capabilities");
    stub.set("GET", "/version", Reply::Json(200, v));
    assert!(matches!(
        f.client(&stub).readiness(ID).await,
        Err(Error::NotSupported { .. })
    ));
    assert_eq!(
        stub.seen()
            .iter()
            .filter(|call| call.path == "/readyz")
            .count(),
        1
    );
}

/// Each case is one `/readyz` reply and the state an operator sees.
#[tokio::test]
async fn plane_readiness_reports_only_what_matrix_answered() {
    let f = Fixture::new();
    let stub = f.matrix().await;
    let client = f.client(&stub);
    for (reply, expected) in [
        (Reply::Json(200, json!({"ok": true})), "ready"),
        (Reply::Json(200, json!({"ok": false})), "unknown"),
        (
            Reply::Json(503, json!({"ok": false, "status": "draining"})),
            "not_ready",
        ),
        (
            Reply::Json(503, json!({"ok": false, "status": "store not ready"})),
            "not_ready",
        ),
        // A proxy can answer 503 for a Matrix it cannot reach.
        (Reply::Json(503, json!({"error": "no upstream"})), "unknown"),
        (Reply::Json(503, json!({"ok": true})), "unknown"),
        (Reply::Json(500, json!({"ok": false})), "unknown"),
        (Reply::Json(403, json!({})), "unknown"),
        (Reply::Json(200, json!({"ok": "true"})), "unknown"),
        (Reply::Json(200, json!(["ok"])), "unknown"),
        (Reply::Empty, "unknown"),
    ] {
        let label = format!("{reply:?}");
        stub.set("GET", "/readyz", reply);
        assert_eq!(
            client.plane_readiness(true).await,
            (expected, expected),
            "{label}"
        );
    }
    // One address is read once, without credentials or version discovery.
    let seen = stub.seen();
    assert_eq!(seen.len(), 11);
    assert!(seen.iter().all(|call| call.path == "/readyz"));
    assert!(!stub.saw_value(SERVICE) && !stub.saw_value(OPERATOR));
    assert_eq!(
        client.plane_readiness(false).await,
        ("unknown", "not_configured")
    );
}

#[tokio::test]
async fn plane_readiness_reads_separate_addresses_and_ends_on_a_silent_one() {
    let f = Fixture::new();
    let (control, query) = (f.matrix().await, f.matrix().await);
    control.set("GET", "/readyz", Reply::Json(200, json!({"ok": true})));
    query.set("GET", "/readyz", Reply::Json(503, json!({"ok": false})));
    let client = f.split_client(&control, Some(&query));
    assert_eq!(client.plane_readiness(true).await, ("ready", "not_ready"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let client = Client::new(
        crate::body_budget::Budget::new(None, None).unwrap(),
        Settings {
            control_url: Some(Url::parse(&control.url()).unwrap()),
            ..Settings::default()
        },
        Some(&url),
        &f.policy,
    )
    .unwrap()
    .unwrap();
    let started = Instant::now();
    assert_eq!(client.plane_readiness(true).await, ("ready", "unknown"));
    silent.abort();
    assert!(
        started.elapsed() < READ,
        "readiness has its own short limit"
    );
}

#[tokio::test]
#[ignore = "needs a disposable TLS Matrix control process that advertises journal-filters"]
async fn live_journal_lookup_filters_matrix_refusals_by_console_action_id() {
    let url = std::env::var("S08_MATRIX_LIVE_URL").unwrap();
    let parsed = Url::parse(&url).unwrap();
    assert!(matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(parsed.scheme(), "https");
    let policy = OutboundPolicy::from_env().unwrap();
    let client = Client::new(
        crate::body_budget::Budget::new(None, None).unwrap(),
        Settings {
            token_ref: Some("S08_MATRIX_LIVE_MGMT".into()),
            ..Settings::default()
        },
        Some(&url),
        &policy,
    )
    .unwrap()
    .unwrap();
    let typed = Secret::new(crate::config::resolve_secret("S08_MATRIX_LIVE_RW").unwrap());
    let admin = admin(false);
    let primary = uuid::Uuid::new_v4().to_string();
    let unrelated = uuid::Uuid::new_v4().to_string();
    for id in [&primary, &unrelated] {
        let missing = format!("s08-unregistered-{id}");
        let err = client
            .sync(&admin, id, &missing, Some(&typed))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Refused { code, request_id, seen_as: None, .. }
                if code == "not_covered" && request_id == id),
            "unexpected Matrix refusal: {err:?}"
        );
    }
    let filters = JournalFilters {
        refusals: true,
        request_id: Some(&primary),
        ..JournalFilters::default()
    };
    let journal = client.journal(&admin, &primary, &filters).await.unwrap();
    assert_eq!(journal.entries.len(), 1);
    let row = &journal.entries[0];
    assert_eq!(row.request_id.as_deref(), Some(primary.as_str()));
    assert_eq!(row.outcome, "refused");
    assert_eq!(row.refusal_code.as_deref(), Some("not_covered"));
    assert_eq!(row.tenant, "tenant-a");
}

#[test]
fn reset_pass_decodes_matrix_boolean_response() {
    // Matrix returns the store's boolean result verbatim, including false
    // when there is no pass to reset.
    for (body, expected) in [
        (r#"{"assetRef":"documents@1","reset":true}"#, true),
        (r#"{"assetRef":"documents@1","reset":false}"#, false),
    ] {
        let response: ResetPassResponse = serde_json::from_str(body).unwrap();
        assert_eq!(response.asset_ref, "documents@1");
        assert_eq!(response.reset, expected);
    }
}

#[test]
fn matrix_role_helpers_match_exact_typed_grants_and_ignore_unfamiliar_values() {
    assert!(ActionRole::Rw.granted_in(&["custom".into(), "rw".into()]));
    assert!(!ActionRole::Rw.granted_in(&["RW".into(), "view".into(), "mgmt".into()]));
    assert!(ActionRole::Mgmt.granted_in(&["mgmt".into(), "future-role".into()]));
    assert!(!ActionRole::Mgmt.granted_in(&["MGMT".into(), "ro".into()]));

    assert_eq!(
        MatrixPlaneRole::parse("control"),
        Some(MatrixPlaneRole::Control)
    );
    assert_eq!(
        MatrixPlaneRole::parse("query"),
        Some(MatrixPlaneRole::Query)
    );
    assert_eq!(MatrixPlaneRole::parse("all"), Some(MatrixPlaneRole::All));
    assert_eq!(MatrixPlaneRole::parse("CONTROL"), None);
    assert_eq!(MatrixPlaneRole::parse("unknown"), None);
    assert!(MatrixPlaneRole::Control.serves(Plane::Control));
    assert!(!MatrixPlaneRole::Control.serves(Plane::Query));
    assert!(MatrixPlaneRole::Query.serves(Plane::Query));
    assert!(!MatrixPlaneRole::Query.serves(Plane::Control));
    assert!(MatrixPlaneRole::All.serves(Plane::Control));
    assert!(MatrixPlaneRole::All.serves(Plane::Query));
}
