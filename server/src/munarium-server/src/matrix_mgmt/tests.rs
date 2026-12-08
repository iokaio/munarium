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

fn version() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/matrix-management/version.json"
    ))
    .unwrap()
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
            role: "mgmt".into(),
            disabled_mode: false,
        },
        view_only: false,
        csrf: String::new(),
        binding: String::new(),
        session: Some("session-a".into()),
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
    let mut identity = who();
    identity["operator"] = json!(false);
    identity["roles"] = json!(["mgmt"]);
    stub.set("GET", "/v1/whoami", Reply::Json(200, identity.clone()));
    assert!(
        matches!(client.sync(&admin, ID, "example", Some(&typed)).await,
        Err(Error::Refused { code, .. }) if code == "forbidden")
    );
    identity["roles"] = json!(["rw"]);
    stub.set("GET", "/v1/whoami", Reply::Json(200, identity));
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
    let writes: Vec<_> = stub
        .seen()
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        header(&writes[0], AUTHORIZATION.as_str()),
        Some(format!("Bearer {TYPED}").as_str())
    );
    assert_eq!(header(&writes[0], CONSOLE_SESSION), Some("session-a"));
    assert_eq!(header(&writes[0], OPERATOR_TOKEN), None);
    assert!(!stub.saw_value(SERVICE));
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
        let result = client.perform(Call::new(op), &admin, ID, write, None).await;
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

#[tokio::test]
#[ignore = "needs a disposable TLS Matrix control process that advertises journal-filters"]
async fn live_journal_lookup_filters_matrix_refusals_by_console_action_id() {
    let url = std::env::var("S08_MATRIX_LIVE_URL").unwrap();
    let parsed = Url::parse(&url).unwrap();
    assert!(matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(parsed.scheme(), "https");
    let policy = OutboundPolicy::from_env().unwrap();
    let client = Client::new(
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
            matches!(&err, Error::Refused { code, request_id, seen_as: Some(_), .. }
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
