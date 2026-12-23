// SPDX-License-Identifier: Apache-2.0

use std::{fs, path::PathBuf};

use ring::rand::{SecureRandom, SystemRandom};

use super::*;
use crate::auth::Secret;

struct ProjectedToken(PathBuf);

impl ProjectedToken {
    fn create() -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/objstore-tests");
        fs::create_dir_all(&dir).unwrap();
        let mut nonce = [0; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let path = dir.join(hex::encode(nonce));
        fs::write(&path, MARKER).unwrap();
        Self(path)
    }
}

#[tokio::test]
async fn azure_hosted_managed_identity_uses_the_platform_header_and_2019_api() {
    let header_file = ProjectedToken::create();
    let kind = Kind::AzBlob;
    let reply = |bearer| {
        ScriptedResponse::json(serde_json::json!({
            "access_token": bearer,
            "expires_on": (Utc::now() + chrono::Duration::hours(1)).timestamp().to_string(),
            "resource": "https://storage.azure.com/", "token_type": "Bearer",
        }))
    };
    let fake = FakeHttp::start([
        reply("fictional-old-bearer"),
        vendor_error(kind, StatusCode::UNAUTHORIZED, "AuthenticationFailed"),
        reply("fictional-new-bearer"),
        listing(kind, &[], None),
    ])
    .await;
    let token = AzureToken::Managed {
        endpoint: fake.base_url.join("MSI/token?slot=fixture").unwrap(),
        client_id: Some("fixture-managed-client".into()),
        identity_header: Some(Secret::File(header_file.0.clone())),
    };
    let builder = MicrosoftAzureBuilder::new()
        .with_account("matrixfixture")
        .with_container_name(BUCKET)
        .with_endpoint(root(&fake));
    let connector = identity_source(
        kind,
        &fake,
        token.route(),
        Box::new(move |wire| {
            let credentials = Credentials::new(wire.clone(), token.clone());
            Ok(Arc::new(
                builder
                    .clone()
                    .with_http_connector(wire)
                    .with_credentials(credentials)
                    .build()?,
            ))
        }),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 4);
    for index in [0, 2] {
        let request = &calls[index];
        let endpoint = fake.base_url.join(&request.path_and_query).unwrap();
        assert_eq!(request.method, Method::GET);
        assert_eq!(endpoint.path(), "/MSI/token");
        let query: BTreeMap<_, _> = endpoint.query_pairs().collect();
        assert_eq!(query["api-version"], "2019-08-01");
        assert_eq!(query["resource"], "https://storage.azure.com/");
        assert_eq!(query["client_id"], "fixture-managed-client");
        assert_eq!(query["slot"], "fixture");
        assert_eq!(request.headers["x-identity-header"], MARKER);
        assert!(!request.headers.contains_key("metadata"));
    }
    for (index, bearer) in [(1, "fictional-old-bearer"), (3, "fictional-new-bearer")] {
        position(&calls[index], kind);
        assert_eq!(
            calls[index].headers[header::AUTHORIZATION],
            format!("Bearer {bearer}")
        );
        assert!(!calls[index].headers.contains_key("x-identity-header"));
    }
}

#[tokio::test]
async fn ecs_container_credentials_need_no_injected_authorization_header() {
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": "fictional-session-credential",
            "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        listing(kind, &[], None),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v2/credentials/fictional-task").unwrap(),
        authorization: None,
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/v2/credentials/fictional-task");
    assert_eq!(calls[0].method, Method::GET);
    assert!(!calls[0].headers.contains_key(header::AUTHORIZATION));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
}

#[tokio::test]
async fn token_transports_check_allow_hosts_before_sending_any_request() {
    use object_store::client::HttpService;

    let fake = FakeHttp::start([]).await;
    let data = fake.base_url.join(BUCKET).unwrap();
    let mut blocked = fake.base_url.join("v1/token").unwrap();
    blocked.set_host(Some("127.0.0.2")).unwrap();
    let imds = blocked.join("/latest/api/token").unwrap();
    for (route, endpoint, method) in [
        (
            AuthRoute::Get(blocked.clone()),
            blocked.clone(),
            Method::GET,
        ),
        (
            AuthRoute::AwsContainer(blocked.clone()),
            blocked.clone(),
            Method::GET,
        ),
        (
            AuthRoute::Post(blocked.clone()),
            blocked.clone(),
            Method::POST,
        ),
        (AuthRoute::AwsImds(blocked.clone()), imds, Method::PUT),
    ] {
        let wire = Wire::new(Kind::Gcs, data.clone(), route, vec!["127.0.0.1".into()]).unwrap();
        let request = http::Request::builder()
            .uri(endpoint.as_str())
            .method(method)
            .body(object_store::client::HttpRequestBody::empty())
            .unwrap();
        let error = wire.call(request).await.unwrap_err();
        assert_eq!(Failure::from_http(error).document(), DocError::OutOfScope);
    }
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn malformed_expired_and_denied_tokens_do_not_reach_the_data_endpoint() {
    let kind = Kind::Gcs;
    for (reply, expected) in [
        (
            vendor_error(kind, StatusCode::FORBIDDEN, "PermissionDenied"),
            DocError::Denied,
        ),
        (
            ScriptedResponse::json(serde_json::json!({ "error": MARKER })),
            DocError::Invalid,
        ),
        (
            ScriptedResponse::json(
                serde_json::json!({ "access_token": MARKER, "expires_in": 0, "token_type": "Bearer" }),
            ),
            DocError::Denied,
        ),
        (
            ScriptedResponse::json(
                serde_json::json!({ "access_token": MARKER, "expires_in": 500, "token_type": "Basic" }),
            ),
            DocError::Denied,
        ),
    ] {
        let fake = FakeHttp::start([reply]).await;
        let endpoint = fake
            .base_url
            .join("computeMetadata/v1/instance/service-accounts/default/token")
            .unwrap();
        let connector = open(
            kind,
            &fake.base_url,
            &["127.0.0.1"],
            Some(GoogleToken::Metadata(endpoint)),
            None,
            None,
        );
        assert_eq!(connector.probe().await.unwrap_err(), expected);
        let calls = fake.requests();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].path_and_query.starts_with("/computeMetadata/"));
        assert!(!format!("{connector:?} {calls:?} {expected}").contains(MARKER));
    }
}

#[tokio::test]
async fn bearer_without_expiry_is_used_for_one_request() {
    let kind = Kind::Gcs;
    let token = || ScriptedResponse::json(serde_json::json!({ "access_token": MARKER }));
    let fake = FakeHttp::start([
        token(),
        listing(kind, &[], None),
        token(),
        listing(kind, &[], None),
    ])
    .await;
    let endpoint = fake
        .base_url
        .join("computeMetadata/v1/instance/service-accounts/default/token")
        .unwrap();
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        Some(GoogleToken::Metadata(endpoint)),
        None,
        None,
    );
    connector.probe().await.unwrap();
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 4);
    for index in [0, 2] {
        assert!(calls[index].path_and_query.starts_with("/computeMetadata/"));
        assert_eq!(
            calls[index + 1].headers[header::AUTHORIZATION],
            format!("Bearer {MARKER}")
        );
    }
}

#[tokio::test]
async fn projected_token_file_failures_stop_before_network_requests() {
    let token = ProjectedToken::create();
    let kind = Kind::Gcs;
    let fake = FakeHttp::start([]).await;
    for (file, contents, expected) in [
        (token.0.with_extension("missing"), None, DocError::Denied),
        (
            token.0.clone(),
            Some(vec![0; wire::MAX_AUTH_BYTES + 1]),
            DocError::TooLarge,
        ),
        (token.0.clone(), Some(vec![0xff]), DocError::Invalid),
    ] {
        if let Some(contents) = contents {
            tokio::fs::write(&file, contents).await.unwrap();
        }
        let auth = GoogleToken::Federation {
            endpoint: fake.base_url.join("v1/token").unwrap(),
            audience: "//iam.googleapis.com/projects/000000000000/locations/global/workloadIdentityPools/fixture/providers/oidc".into(),
            subject_token_file: file,
        };
        let connector = open(kind, &fake.base_url, &["127.0.0.1"], Some(auth), None, None);
        assert_eq!(connector.probe().await.unwrap_err(), expected);
    }
    assert!(fake.requests().is_empty());
}

impl Drop for ProjectedToken {
    fn drop(&mut self) {
        fs::remove_file(&self.0).expect("remove the disposable projected-token file");
    }
}

fn root(fake: &FakeHttp) -> String {
    fake.base_url.as_str().trim_end_matches('/').to_owned()
}

fn identity_source(
    kind: Kind,
    fake: &FakeHttp,
    route: AuthRoute,
    factory: Box<OpenStore>,
) -> ObjectDocumentSource {
    ObjectDocumentSource::open(
        kind,
        fake.base_url.join(BUCKET).unwrap(),
        route,
        "fixture/source".into(),
        PREFIX.into(),
        vec!["127.0.0.1".into()],
        "fixture-class".into(),
        factory,
    )
    .unwrap()
}

fn form(call: &RecordedRequest) -> BTreeMap<String, String> {
    assert_eq!(call.method, Method::POST);
    assert_eq!(
        call.headers[header::CONTENT_TYPE],
        "application/x-www-form-urlencoded"
    );
    assert!(!call.path_and_query.contains('?'));
    let mut url = Url::parse("https://example.com").unwrap();
    url.set_query(Some(std::str::from_utf8(&call.body).unwrap()));
    url.query_pairs().into_owned().collect()
}

fn settings<'a>(values: &'a [(&str, &str)]) -> impl Fn(&str) -> Result<Option<String>> + 'a {
    |name| {
        Ok(values
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string()))
    }
}

#[test]
fn azure_authority_requires_an_https_origin() {
    for authority in [
        "http://example.com",
        "https://example.com/path",
        "https://example.com/?query=1",
    ] {
        let configured = [
            ("AZURE_CLIENT_ID", "fixture-client"),
            ("AZURE_TENANT_ID", "fixture-tenant"),
            ("AZURE_FEDERATED_TOKEN_FILE", "fixture-file"),
            ("AZURE_AUTHORITY_HOST", authority),
        ];
        assert!(matches!(
            AzureToken::from_settings(settings(&configured)),
            Err(DocError::Invalid)
        ));
    }
}

#[test]
fn aws_identity_configuration_rejects_partial_pairs_and_invalid_routes() {
    for name in ["AWS_WEB_IDENTITY_TOKEN_FILE", "AWS_ROLE_ARN"] {
        assert!(matches!(
            AwsIdentity::from_settings("us-east-1", settings(&[(name, "fixture")])),
            Err(DocError::Invalid)
        ));
    }
    for relative in [
        "https://example.com",
        "//example.com/path",
        "/\\example.com",
        "/path#fragment",
    ] {
        let configured = [("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", relative)];
        assert!(matches!(
            AwsIdentity::from_settings("us-east-1", settings(&configured)),
            Err(DocError::Invalid)
        ));
    }
    for full in [
        "ftp://127.0.0.1/role",
        "http://user@127.0.0.1/role",
        "http://127.0.0.1/role#fragment",
    ] {
        let configured = [("AWS_CONTAINER_CREDENTIALS_FULL_URI", full)];
        assert!(matches!(
            AwsIdentity::from_settings("us-east-1", settings(&configured)),
            Err(DocError::Invalid)
        ));
    }
    for full in [
        "http://169.254.170.24/role",
        "http://169.254.169.254/role",
        "https://example.com/role",
    ] {
        let configured = [("AWS_CONTAINER_CREDENTIALS_FULL_URI", full)];
        assert!(matches!(
            AwsIdentity::from_settings("us-east-1", settings(&configured)),
            Err(DocError::OutOfScope)
        ));
    }
    let relative = [
        (
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "/v2/credentials/fictional-task",
        ),
        (
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            "ignored-fixture-file",
        ),
        ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "ignored-fixture-token"),
    ];
    let AwsIdentity::Container {
        endpoint,
        authorization: None,
    } = AwsIdentity::from_settings("us-east-1", settings(&relative)).unwrap()
    else {
        panic!("expected the ECS relative route without authorization")
    };
    assert_eq!(
        endpoint.as_str(),
        "http://169.254.170.2/v2/credentials/fictional-task"
    );
    let ipv6 = [("AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE", "IPv6")];
    let AwsIdentity::ImdsV2(endpoint) =
        AwsIdentity::from_settings("us-east-1", settings(&ipv6)).unwrap()
    else {
        panic!("expected IPv6 IMDSv2")
    };
    assert_eq!(endpoint.host_str(), Some("[fd00:ec2::254]"));
    let disabled = [("AWS_EC2_METADATA_DISABLED", "true")];
    assert!(matches!(
        AwsIdentity::from_settings("us-east-1", settings(&disabled)),
        Err(DocError::Denied)
    ));
}

#[tokio::test]
async fn local_identity_routes_still_require_allow_hosts_and_one_imds_role_segment() {
    use object_store::client::{HttpRequestBody, HttpService};

    let data = auth::url("https://example.com/fixture").unwrap();
    for address in ["169.254.170.2", "169.254.170.23", "[fd00:ec2::23]"] {
        let endpoint = auth::url(&format!("http://{address}/v2/credentials/fixture")).unwrap();
        let route = AuthRoute::AwsContainer(endpoint.clone());
        let approved =
            Wire::new(Kind::S3, data.clone(), route.clone(), vec![address.into()]).unwrap();
        assert_eq!(approved.check_auth(&endpoint), Ok(()));
        let blocked = Wire::new(Kind::S3, data.clone(), route, Vec::new()).unwrap();
        assert_eq!(blocked.check_auth(&endpoint), Err(DocError::OutOfScope));
    }
    let endpoint = auth::url("http://[fd00:ec2::254]").unwrap();
    let wire = Wire::new(
        Kind::S3,
        data,
        AuthRoute::AwsImds(endpoint.clone()),
        vec!["[fd00:ec2::254]".into()],
    )
    .unwrap();
    assert_eq!(wire.check_auth(&endpoint), Ok(()));
    for role in ["one/two", "one%2Ftwo", "one%2Etwo", "../role"] {
        let endpoint = endpoint
            .join(&format!(
                "/latest/meta-data/iam/security-credentials/{role}"
            ))
            .unwrap();
        let request = http::Request::get(endpoint.as_str())
            .body(HttpRequestBody::empty())
            .unwrap();
        assert_eq!(
            Failure::from_http(wire.call(request).await.unwrap_err()).document(),
            DocError::OutOfScope
        );
    }
}

#[test]
fn aws_local_ipv6_identity_routes_accept_bracketed_and_unbracketed_allow_hosts() {
    let data = auth::url("https://example.com/fixture").unwrap();
    for (address, route) in [
        (
            "fd00:ec2::23",
            AuthRoute::AwsContainer as fn(Url) -> AuthRoute,
        ),
        ("fd00:ec2::254", AuthRoute::AwsImds),
    ] {
        let endpoint = auth::url(&format!("http://[{address}]/")).unwrap();
        for allowed in [
            address.into(),
            format!("[{address}]"),
            address.to_uppercase(),
        ] {
            let wire = Wire::new(
                Kind::S3,
                data.clone(),
                route(endpoint.clone()),
                vec![allowed],
            )
            .unwrap();
            assert_eq!(wire.check_auth(&endpoint), Ok(()), "{address}");
        }
    }
}

#[tokio::test]
async fn gcs_service_account_resolves_and_signs_a_read_only_assertion() {
    use base64::{
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        Engine,
    };
    use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
    use rsa::{pkcs8::EncodePrivateKey, rand_core::OsRng, traits::PublicKeyParts, RsaPrivateKey};

    for reference in [
        "raw",
        "env:",
        "env:9BAD",
        "env:INVALID=VALUE",
        "file:",
        "file:  ",
        "file:broken\0",
    ] {
        assert!(matches!(
            GoogleToken::new(GcsAuth::ServiceAccount {
                credential_ref: reference.into()
            }),
            Err(DocError::Invalid)
        ));
    }
    let fake = FakeHttp::start([google_token(MARKER), listing(Kind::Gcs, &[], None)]).await;
    let key_file = ProjectedToken::create();
    let endpoint = fake.base_url.join("oauth2/token").unwrap();
    let key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let der = key.to_pkcs8_der().unwrap();
    let service_account = "storage-fixture@example.com";
    let token = GoogleToken::Key {
        endpoint,
        reference: format!("file:{}", key_file.0.display()),
    };
    let connector = open(
        Kind::Gcs,
        &fake.base_url,
        &["127.0.0.1"],
        Some(token),
        None,
        None,
    );
    assert_eq!(connector.probe().await.unwrap_err(), DocError::Invalid);
    assert!(fake.requests().is_empty());
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
        STANDARD.encode(der.as_bytes())
    );
    fs::write(
        &key_file.0,
        serde_json::json!({ "client_email": service_account, "private_key": pem }).to_string(),
    )
    .unwrap();
    assert!(GoogleToken::new(GcsAuth::ServiceAccount {
        credential_ref: format!("file:{}", key_file.0.display())
    })
    .is_ok());
    assert!(GoogleToken::new(GcsAuth::ServiceAccount {
        credential_ref: "env:MATRIX_FIXTURE_SERVICE_ACCOUNT".into()
    })
    .is_ok());
    connector.probe().await.unwrap();
    let requests = fake.requests();
    let fields = form(&requests[0]);
    assert_eq!(
        fields["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    let (message, signature) = fields["assertion"].rsplit_once('.').unwrap();
    let (header, claims) = message.split_once('.').unwrap();
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
    assert_eq!(header["alg"], "RS256");
    assert_eq!(claims["iss"], service_account);
    assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/devstorage.read_only"
    );
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        3600
    );
    let public = RsaPublicKeyComponents {
        n: key.n().to_bytes_be(),
        e: key.e().to_bytes_be(),
    };
    assert!(public
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            message.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap()
        )
        .is_ok());
    assert_eq!(
        requests[1].headers[header::AUTHORIZATION],
        format!("Bearer {MARKER}")
    );
}

#[tokio::test]
async fn azure_vm_imds_retries_not_found_and_gone_with_a_separate_backoff() {
    let kind = Kind::AzBlob;
    let fake = FakeHttp::start([
        ScriptedResponse::new(StatusCode::NOT_FOUND, ""),
        ScriptedResponse::new(StatusCode::GONE, ""),
        ScriptedResponse::json(serde_json::json!({
            "access_token": MARKER, "expires_on": (Utc::now() + chrono::Duration::hours(1)).timestamp(),
            "token_type": "Bearer",
        })),
        listing(kind, &[], None),
    ]).await;
    let endpoint = fake
        .base_url
        .join("metadata/identity/oauth2/token")
        .unwrap();
    let connector = open(
        kind,
        &fake.base_url,
        &["127.0.0.1"],
        None,
        None,
        Some(&endpoint),
    );
    connector.probe().await.unwrap();
    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    for attempt in 0..2 {
        assert_eq!(
            requests[attempt].path_and_query,
            requests[attempt + 1].path_and_query
        );
        assert!(
            requests[attempt + 1]
                .received_at
                .duration_since(requests[attempt].received_at)
                >= Duration::from_secs(2_u64.pow(attempt as u32 + 1))
        );
    }
}

#[tokio::test]
async fn aws_sts_query_errors_use_retry_budget_before_the_bucket_read() {
    let kind = Kind::S3;
    let token_file = ProjectedToken::create();
    let sts_error = |status, code| {
        xml(
        status,
        format!("<ErrorResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><Error><Type>Sender</Type><Code>{code}</Code><Message>fixture</Message></Error><RequestId>fixture-request</RequestId></ErrorResponse>")
    )
    };
    let fake = FakeHttp::start([
        sts_error(StatusCode::BAD_REQUEST, "IDPCommunicationError"),
        sts_error(StatusCode::FORBIDDEN, "Throttling"),
        xml(StatusCode::OK, format!(
            "<AssumeRoleWithWebIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>fixture-access-id</AccessKeyId><SecretAccessKey>fixture-example-only</SecretAccessKey><SessionToken>fictional-session</SessionToken><Expiration>{}</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
            (Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
        )),
        listing(kind, &[], None),
    ]).await;
    let auth = AwsIdentity::Web {
        endpoint: fake.base_url.join("sts").unwrap(),
        file: token_file.0.clone(),
        role: "arn:aws:iam::123456789012:role/MatrixFixture".into(),
        session: "fixture-session".into(),
    };
    let connector = aws_source(&fake, auth);
    connector.list_changes(None, LIMITS).await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 4);
    assert!(calls[..3].iter().all(|call| call.method == Method::POST));
    assert_eq!(calls[3].method, Method::GET);
}

#[tokio::test]
async fn empty_s3_head_400_refreshes_once_then_reports_invalid() {
    let kind = Kind::S3;
    let token = |session| {
        ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": session, "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        }))
    };
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        token("fictional-first"),
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::BAD_REQUEST, "ExpiredToken"),
        token("fictional-second"),
        head_error(kind, StatusCode::BAD_REQUEST, "ExpiredToken"),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v2/credentials/fixture").unwrap(),
        authorization: None,
    };
    let connector = aws_source(&fake, auth);
    assert_eq!(
        connector.list_changes(None, LIMITS).await,
        Err(DocError::Invalid)
    );
    let calls = fake.requests();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[2].method, Method::HEAD);
    assert_eq!(calls[4].method, Method::HEAD);
    assert_eq!(calls[2].headers["x-amz-security-token"], "fictional-first");
    assert_eq!(calls[4].headers["x-amz-security-token"], "fictional-second");
}

#[tokio::test]
async fn empty_s3_head_400_recovers_after_refresh() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        foundation_token(kind, "fictional-first"),
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::BAD_REQUEST, "ExpiredToken"),
        foundation_token(kind, "fictional-second"),
        object(kind, v, 3, ""),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v2/credentials/fixture").unwrap(),
        authorization: None,
    };
    let page = aws_source(&fake, auth)
        .list_changes(None, LIMITS)
        .await
        .unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[2].headers["x-amz-security-token"], "fictional-first");
    assert_eq!(calls[4].headers["x-amz-security-token"], "fictional-second");
    assert_pinned(&calls[2], Method::HEAD, upsert(&page));
    assert_pinned(&calls[4], Method::HEAD, upsert(&page));
}

#[tokio::test]
async fn s3_missing_head_disambiguation_refreshes_expired_list_credentials() {
    let kind = Kind::S3;
    let v = tag(kind, 1);
    let fake = FakeHttp::start([
        foundation_token(kind, "fictional-first"),
        sparse_listing(kind, &[("report.txt", v, 3)], None),
        head_error(kind, StatusCode::NOT_FOUND, "NoSuchKey"),
        foundation_auth_error(kind),
        foundation_token(kind, "fictional-second"),
        listing(kind, &[], None),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v2/credentials/fixture").unwrap(),
        authorization: None,
    };
    assert_eq!(
        aws_source(&fake, auth).list_changes(None, LIMITS).await,
        Err(DocError::VersionChanged)
    );
    let calls = fake.requests();
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[3].path_and_query, calls[5].path_and_query);
    assert_eq!(calls[3].headers["x-amz-security-token"], "fictional-first");
    assert_eq!(calls[5].headers["x-amz-security-token"], "fictional-second");
}

pub(super) fn aws_source(fake: &FakeHttp, auth: AwsIdentity) -> ObjectDocumentSource {
    let retry = RetryConfig {
        max_retries: 0,
        ..Default::default()
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(fake))
        .with_allow_http(true)
        .with_retry(retry);
    identity_source(
        Kind::S3,
        fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    )
}

#[tokio::test]
async fn azure_workload_identity_requests_only_the_storage_resource() {
    let token_file = ProjectedToken::create();
    let kind = Kind::AzBlob;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "access_token": "fictional-storage-bearer", "expires_in": 3600, "token_type": "Bearer",
        })),
        listing(kind, &[], None),
    ])
    .await;
    let tenant = "fixture-tenant";
    let token = AzureToken::Federated {
        endpoint: fake
            .base_url
            .join(&format!("{tenant}/oauth2/v2.0/token"))
            .unwrap(),
        client_id: "fixture-client".into(),
        token_file: token_file.0.clone(),
    };
    let builder = MicrosoftAzureBuilder::new()
        .with_account("matrixfixture")
        .with_container_name(BUCKET)
        .with_endpoint(root(&fake));
    let connector = identity_source(
        kind,
        &fake,
        token.route(),
        Box::new(move |wire| {
            let credentials = Credentials::new(wire.clone(), token.clone());
            Ok(Arc::new(
                builder
                    .clone()
                    .with_http_connector(wire)
                    .with_credentials(credentials)
                    .build()?,
            ))
        }),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/fixture-tenant/oauth2/v2.0/token");
    let request = form(&calls[0]);
    assert_eq!(request["grant_type"], "client_credentials");
    assert_eq!(request["scope"], "https://storage.azure.com/.default");
    assert_eq!(request["client_id"], "fixture-client");
    assert_eq!(
        request["client_assertion_type"],
        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
    );
    assert_eq!(request["client_assertion"], MARKER);
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        "Bearer fictional-storage-bearer"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}

#[tokio::test]
async fn s3_web_identity_exchanges_the_projected_token_in_a_form() {
    let token_file = ProjectedToken::create();
    let kind = Kind::S3;
    let expire = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let sts_reply = |session| {
        xml(StatusCode::OK, format!(
        "<AssumeRoleWithWebIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>fixture-access-id</AccessKeyId><SecretAccessKey>fixture-example-only</SecretAccessKey><SessionToken>{session}</SessionToken><Expiration>{expire}</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"
    ))
    };
    let fake = FakeHttp::start([
        sts_reply("fictional-session-credential"),
        listing(kind, &[], None),
        vendor_error(kind, StatusCode::BAD_REQUEST, "TokenRefreshRequired"),
        sts_reply("fictional-renewed-session"),
        listing(kind, &[], None),
    ])
    .await;
    let role = "arn:aws:iam::000000000000:role/fixture-reader";
    let auth = AwsIdentity::Web {
        endpoint: fake.base_url.clone(),
        file: token_file.0.clone(),
        role: role.into(),
        session: "fixture-session".into(),
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    tokio::fs::write(&token_file.0, "fictional-rotated-projection")
        .await
        .unwrap();
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[0].path_and_query, "/");
    let request = form(&calls[0]);
    assert_eq!(request["Action"], "AssumeRoleWithWebIdentity");
    assert_eq!(request["RoleArn"], role);
    assert_eq!(request["WebIdentityToken"], MARKER);
    assert_eq!(request["Version"], "2011-06-15");
    assert!(!request.contains_key("Policy"));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert!(calls[1].body.is_empty());
    position(&calls[2], kind);
    assert_eq!(
        calls[2].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert_eq!(
        form(&calls[3])["WebIdentityToken"],
        "fictional-rotated-projection"
    );
    position(&calls[4], kind);
    assert_eq!(
        calls[4].headers["x-amz-security-token"],
        "fictional-renewed-session"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}

#[tokio::test]
async fn s3_container_authorization_stays_at_the_credential_endpoint() {
    let token_file = ProjectedToken::create();
    let kind = Kind::S3;
    let fake = FakeHttp::start([
        ScriptedResponse::json(serde_json::json!({
            "AccessKeyId": "fixture-access-id", "SecretAccessKey": "fixture-example-only",
            "Token": "fictional-session-credential",
            "Expiration": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        listing(kind, &[], None),
    ])
    .await;
    let auth = AwsIdentity::Container {
        endpoint: fake.base_url.join("v1/credentials?task=fixture").unwrap(),
        authorization: Some(Secret::File(token_file.0.clone())),
    };
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_endpoint(root(&fake))
        .with_allow_http(true);
    let connector = identity_source(
        kind,
        &fake,
        auth.route(),
        Box::new(move |wire| Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))),
    );
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].method, Method::GET);
    assert_eq!(calls[0].path_and_query, "/v1/credentials?task=fixture");
    assert_eq!(calls[0].headers[header::AUTHORIZATION], MARKER);
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers["x-amz-security-token"],
        "fictional-session-credential"
    );
    assert_ne!(calls[1].headers[header::AUTHORIZATION], MARKER);
}

#[tokio::test]
async fn gcs_federation_requests_a_read_only_storage_scope() {
    let token_file = ProjectedToken::create();
    let kind = Kind::Gcs;
    let fake = FakeHttp::start([
        google_token("fictional-federated-bearer"),
        listing(kind, &[], None),
    ])
    .await;
    let audience = "//iam.googleapis.com/projects/000000000000/locations/global/workloadIdentityPools/fixture/providers/oidc";
    let auth = GoogleToken::Federation {
        endpoint: fake.base_url.join("v1/token").unwrap(),
        audience: audience.into(),
        subject_token_file: token_file.0.clone(),
    };
    let connector = open(kind, &fake.base_url, &["127.0.0.1"], Some(auth), None, None);
    connector.probe().await.unwrap();
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path_and_query, "/v1/token");
    let request = form(&calls[0]);
    assert_eq!(
        request["grant_type"],
        "urn:ietf:params:oauth:grant-type:token-exchange"
    );
    assert_eq!(
        request["scope"],
        "https://www.googleapis.com/auth/devstorage.read_only"
    );
    assert_eq!(request["audience"], audience);
    assert_eq!(request["subject_token"], MARKER);
    assert!(!calls[0].headers.contains_key(header::AUTHORIZATION));
    position(&calls[1], kind);
    assert_eq!(
        calls[1].headers[header::AUTHORIZATION],
        "Bearer fictional-federated-bearer"
    );
    assert!(!format!("{connector:?} {calls:?}").contains(MARKER));
}
