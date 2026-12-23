// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::{
    http::{HeaderMap, StatusCode},
    routing::{get, put},
    Json, Router,
};
use serde_json::json;

fn egress(hosts: &[&str], private: bool) -> EgressSpec {
    EgressSpec {
        allow_hosts: hosts.iter().map(|host| (*host).into()).collect(),
        allow_private_ranges: private,
    }
}

async fn serve(router: Router) -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    (
        url,
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
    )
}

fn response() -> serde_json::Value {
    json!({
        "AccessKeyId":"FictionalRoleKey", "SecretAccessKey":"fictional-role-secret",
        "Token":"fictional-session", "Expiration":"2099-01-01T00:00:00Z"
    })
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[test]
fn container_and_imds_endpoints_require_allowed_hosts_and_private_ranges() {
    assert!(
        matches!(MetadataProvider::ecs_url("//example.com"), Err(r) if r.code == "credential_unresolved")
    );
    let raw = MetadataProvider::ecs_url("/v2/credentials/fictional?example=1").unwrap();
    assert!(raw.starts_with("http://169.254.170.2/"));
    assert!(
        matches!(MetadataProvider::container(&raw, &egress(&[ECS_HOST], false), None, None),
        Err(r) if r.code == "policy_denied")
    );
    assert!(
        matches!(MetadataProvider::container(&raw, &EgressSpec::default(), None, None),
        Err(r) if r.code == "policy_denied")
    );
    for uri in [
        "http://169.254.170.23/v1/credentials",
        "http://[fd00:ec2::23]/v1/credentials",
    ] {
        assert!(MetadataProvider::container(
            uri,
            &egress(&["169.254.170.23", "[fd00:ec2::23]"], true),
            None,
            None
        )
        .is_ok());
    }
    let public = egress(&["example.com"], false);
    for uri in [
        "http://example.com/credentials",
        "https://ignored@example.com/credentials",
        "https://example.com/credentials#fragment",
    ] {
        assert!(
            matches!(MetadataProvider::container(uri, &public, None, None), Err(r) if r.code == "policy_denied")
        );
    }
    assert!(
        MetadataProvider::container("https://example.com/credentials", &public, None, None).is_ok()
    );
    assert!(
        matches!(MetadataProvider::imds(&egress(&[IMDS_HOST], false), None, None), Err(r) if r.code == "policy_denied")
    );
    assert!(
        matches!(MetadataProvider::imds(&egress(&[ECS_HOST], true), None, None), Err(r) if r.code == "policy_denied")
    );
    assert!(MetadataProvider::imds(&egress(&[IMDS_HOST], true), None, None).is_ok());
    let v6 = MetadataProvider::imds(&egress(&[IMDS_IPV6], true), None, Some("IPv6")).unwrap();
    assert_eq!(v6.url.host_str(), Some(IMDS_IPV6));
    for mode in ["ipv6", "IPV6", "IpV6"] {
        let endpoint =
            MetadataProvider::imds(&egress(&[IMDS_IPV6], true), None, Some(mode)).unwrap();
        assert_eq!(endpoint.url.host_str(), Some(IMDS_IPV6));
    }
    let v4 = MetadataProvider::imds(&egress(&[IMDS_HOST], true), None, Some("ipv4")).unwrap();
    assert_eq!(v4.url.host_str(), Some(IMDS_HOST));
    assert!(
        matches!(MetadataProvider::imds(&egress(&[IMDS_HOST], true), None, Some("IPv6")), Err(r) if r.code == "policy_denied")
    );
    let alternative = MetadataProvider::imds(
        &egress(&["localhost"], true),
        Some("http://localhost:8000/"),
        Some("IPv6"),
    )
    .unwrap();
    assert_eq!(alternative.url.as_str(), "http://localhost:8000/");
    assert!(
        matches!(MetadataProvider::imds(&egress(&["example.com"], true), Some("http://example.com/"), None), Err(r) if r.code == "policy_denied")
    );
}

#[tokio::test]
async fn container_credential_get_honors_inline_and_file_authorization() {
    let router = Router::new()
        .route(
            "/inline",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers[AUTHORIZATION], "fictional-inline");
                Json(response())
            }),
        )
        .route(
            "/file",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers[AUTHORIZATION], "fictional-file");
                Json(response())
            }),
        )
        .route(
            "/expired",
            get(|| async {
                let mut expired = response();
                expired["Expiration"] = json!("2001-01-01T00:00:00Z");
                Json(expired)
            }),
        );
    let (url, task) = serve(router).await;
    let client = client();
    let egress = egress(&["127.0.0.1"], true);
    let provider = |path: &str, file, token| {
        MetadataProvider::container(url.join(path).unwrap().as_str(), &egress, file, token).unwrap()
    };
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    tokio::fs::create_dir_all(&target).await.unwrap();
    let path = target.join(format!("dynamo-test-token-{}", std::process::id()));
    tokio::fs::write(&path, "fictional-file\n").await.unwrap();
    let inline = provider("inline", None, Some("fictional-inline".into()));
    let file = provider("file", Some(path.clone()), Some("ignored-inline".into()));
    let inline_result = inline.credentials(&client, None).await;
    let file_result = file.credentials(&client, None).await;
    tokio::fs::remove_file(&path).await.unwrap();
    assert!(inline_result.is_ok() && file_result.is_ok());
    assert!(
        file.credentials(&client, None).await.is_ok(),
        "a valid temporary session is cached"
    );
    assert!(
        matches!(provider("expired", None, None).credentials(&client, None).await,
        Err(r) if r.code == "credential_unresolved" && !r.message.contains("fictional-session"))
    );
    assert!(sensitive("fictional-header").unwrap().is_sensitive());
    assert!(sensitive("fictional\r\nheader").is_err());
    task.abort();
}

#[tokio::test]
async fn imdsv2_exchanges_a_token_before_reading_role_credentials() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let retry = Arc::new(AtomicBool::new(false));
    let router = Router::new()
        .route(
            "/latest/api/token",
            put(move |headers: HeaderMap| {
                let retry = retry.clone();
                async move {
                    assert_eq!(headers[IMDS_TOKEN_TTL], "60");
                    if retry.swap(true, Ordering::SeqCst) {
                        (StatusCode::OK, "fictional-imds-session")
                    } else {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "fictional-metadata-unavailable",
                        )
                    }
                }
            }),
        )
        .route(
            IMDS_ROLE_PATH,
            get(|headers: HeaderMap| async move {
                assert_eq!(headers[IMDS_TOKEN], "fictional-imds-session");
                "fictional-role\n"
            }),
        )
        .route(
            "/latest/meta-data/iam/security-credentials/fictional-role",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers[IMDS_TOKEN], "fictional-imds-session");
                let mut credentials = response();
                credentials["Code"] = json!("Success");
                Json(credentials)
            }),
        );
    let (url, task) = serve(router).await;
    assert!(MetadataProvider::new(url, Source::Imds)
        .credentials(&client(), None)
        .await
        .is_ok());
    task.abort();
}

#[tokio::test]
async fn imds_put_failure_has_no_tokenless_fallback_and_redacts_the_error() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let gets = Arc::new(AtomicUsize::new(0));
    let guard = gets.clone();
    let router = Router::new()
        .route(
            "/latest/api/token",
            put(|| async { (StatusCode::FORBIDDEN, "fictional-token-echo") }),
        )
        .route(
            IMDS_ROLE_PATH,
            get(move || async move {
                guard.fetch_add(1, Ordering::SeqCst);
            }),
        );
    let (url, task) = serve(router).await;
    let error = MetadataProvider::new(url, Source::Imds)
        .credentials(&client(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, "credential_unresolved");
    assert!(!format!("{error} {error:?}").contains("fictional-token-echo"));
    assert_eq!(gets.load(Ordering::SeqCst), 0);
    task.abort();
}
