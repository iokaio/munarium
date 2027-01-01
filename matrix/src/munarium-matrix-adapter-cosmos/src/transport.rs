// SPDX-License-Identifier: Apache-2.0
use std::ffi::OsString;
use std::net::IpAddr;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::Utc;
use munarium_matrix_adapter::Result;
use munarium_matrix_core::{Refusal, RefusalClass};
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};

/// Return only the addresses this client is permitted to dial. Passing the
/// checked addresses to reqwest keeps resolution and connection on one path.
pub(crate) struct PublicDns;

impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let allowed = addresses
                .filter(|address| public_address(address.ip()))
                .collect::<Vec<_>>();
            if allowed.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "no public Cosmos DB address",
                )
                .into());
            }
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            let [first, second, third, _] = ip.octets();
            !(matches!(first, 0 | 127 | 224..=255)
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_documentation()
                || (first == 100 && (64..=127).contains(&second))
                || (first == 192 && second == 0 && third == 0)
                || (first == 198 && matches!(second, 18 | 19)))
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => public_address(IpAddr::V4(mapped)),
            // IPv6 global unicast space, excluding documentation ranges.
            None => {
                let segments = ip.segments();
                segments[0] & 0xe000 == 0x2000 && segments[..2] != [0x2001, 0x0db8]
            }
        },
    }
}

const API_VERSION: &str = "2018-12-31";
const SCOPE: &str = "https://cosmos.azure.com/.default";
const RESOURCE: &str = "https://cosmos.azure.com";
const IMDS: &str = "http://169.254.169.254/metadata/identity/oauth2/token";
const LOGIN_HOST: &str = "login.microsoftonline.com";
const MAX_RETRIES: usize = 3;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthMode {
    #[default]
    ManagedIdentity,
    WorkloadIdentity,
    EmulatorKey,
}

// Neither this type nor the transport prints credential material.
pub(crate) enum Auth {
    ClassToken(String),
    ManagedIdentity {
        endpoint: Url,
        platform_header: Option<HeaderValue>,
    },
    WorkloadIdentity {
        endpoint: Url,
    },
    EmulatorKey(ring::hmac::Key),
}

pub(crate) enum Authorization {
    Aad(String),
    Master,
}

pub(crate) fn allow_host(allow_hosts: &[String], endpoint: &Url) -> Result<()> {
    if endpoint.host_str().is_some_and(|host| {
        allow_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }) {
        return Ok(());
    }
    Err(Refusal::new(
        RefusalClass::Denied,
        "egress_denied",
        "Cosmos DB endpoint or identity host is outside egress.allowHosts",
    ))
}

impl Auth {
    pub(crate) fn class_token(token: &str) -> Result<Self> {
        if token.is_empty()
            || token
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return Err(credential("invalid Cosmos DB class access token"));
        }
        Ok(Self::ClassToken(token.to_owned()))
    }

    pub(crate) fn new(
        mode: AuthMode,
        allow_hosts: &[String],
        account_key: Option<&str>,
    ) -> Result<Self> {
        match mode {
            AuthMode::ManagedIdentity => Self::managed_identity(
                allow_hosts,
                std::env::var_os("IDENTITY_ENDPOINT"),
                std::env::var_os("IDENTITY_HEADER"),
            ),
            AuthMode::WorkloadIdentity => {
                let mut endpoint =
                    Url::parse(&format!("https://{LOGIN_HOST}/")).expect("fixed Entra origin");
                allow_host(allow_hosts, &endpoint)?;
                let tenant = required_env("AZURE_TENANT_ID")?;
                if !resource_id(&tenant) {
                    return Err(credential("AZURE_TENANT_ID is invalid"));
                }
                endpoint.path_segments_mut().expect("HTTPS origin").extend([
                    tenant.as_str(),
                    "oauth2",
                    "v2.0",
                    "token",
                ]);
                Ok(Self::WorkloadIdentity { endpoint })
            }
            AuthMode::EmulatorKey => {
                let key = account_key.ok_or_else(|| {
                    Refusal::invalid(
                        "missing_credential",
                        "the Cosmos emulator needs a credentialRef",
                    )
                })?;
                let bytes = STANDARD
                    .decode(key.trim())
                    .map_err(|_| credential("the Cosmos emulator key must be base64"))?;
                if bytes.is_empty() {
                    return Err(credential("the Cosmos emulator key is empty"));
                }
                Ok(Self::EmulatorKey(ring::hmac::Key::new(
                    ring::hmac::HMAC_SHA256,
                    &bytes,
                )))
            }
        }
    }

    fn managed_identity(
        allow_hosts: &[String],
        platform_endpoint: Option<OsString>,
        platform_secret: Option<OsString>,
    ) -> Result<Self> {
        let (endpoint, platform_header) = match (platform_endpoint, platform_secret) {
            (None, None) => (Url::parse(IMDS).expect("fixed Microsoft IMDS URL"), None),
            (Some(endpoint), Some(secret)) => {
                let endpoint = endpoint
                    .to_str()
                    .and_then(|endpoint| Url::parse(endpoint).ok())
                    .filter(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.host().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.query().is_none()
                            && url.fragment().is_none()
                    })
                    .ok_or_else(|| credential("invalid managed identity endpoint"))?;
                if endpoint.scheme() == "http" && !is_loopback_host(&endpoint) {
                    return Err(credential(
                        "IDENTITY_ENDPOINT must use HTTPS or a loopback HTTP host",
                    ));
                }
                let mut header = secret
                    .to_str()
                    .filter(|value| !value.trim().is_empty())
                    .and_then(|value| HeaderValue::from_str(value).ok())
                    .ok_or_else(|| credential("invalid managed identity header"))?;
                header.set_sensitive(true);
                (endpoint, Some(header))
            }
            _ => {
                return Err(credential(
                    "managed identity requires both IDENTITY_ENDPOINT and IDENTITY_HEADER when either is set",
                ));
            }
        };
        allow_host(allow_hosts, &endpoint)?;
        Ok(Self::ManagedIdentity {
            endpoint,
            platform_header,
        })
    }

    pub(crate) async fn authorize(&self, client: &Client) -> Result<Authorization> {
        let request = match self {
            Self::ClassToken(token) => return Ok(Authorization::Aad(token.clone())),
            Self::ManagedIdentity {
                endpoint,
                platform_header,
            } => {
                let id = std::env::var("AZURE_CLIENT_ID")
                    .ok()
                    .filter(|id| !id.trim().is_empty());
                managed_request(client, endpoint, platform_header.as_ref(), id.as_deref())
            }
            Self::WorkloadIdentity { endpoint } => {
                let client_id = required_env("AZURE_CLIENT_ID")?;
                let path = required_env("AZURE_FEDERATED_TOKEN_FILE")?;
                let assertion = tokio::fs::read_to_string(path)
                    .await
                    .map_err(|_| credential("could not read the Entra federated token file"))?;
                workload_request(client, endpoint, &client_id, assertion.trim())
            }
            Self::EmulatorKey(_) => return Ok(Authorization::Master),
        };
        let response = request.send().await.map_err(|_| {
            Refusal::source_unavailable("Cosmos DB identity endpoint is unavailable")
        })?;
        if response.status() != StatusCode::OK {
            return Err(credential(
                "the Entra identity endpoint refused token acquisition",
            ));
        }
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
        }
        let bytes = limited_body(response, 64 * 1024).await?;
        let token: Token = serde_json::from_slice(&bytes).map_err(|_| {
            credential("the Entra identity endpoint returned an invalid token response")
        })?;
        if token.access_token.trim().is_empty() {
            return Err(credential(
                "the Entra identity endpoint returned an empty token",
            ));
        }
        Ok(Authorization::Aad(token.access_token))
    }

    fn header(
        &self,
        authorization: &Authorization,
        method: &Method,
        resource_type: &str,
        resource_id: &str,
        date: &str,
    ) -> Result<HeaderValue> {
        let (kind, signature) = match (self, authorization) {
            (_, Authorization::Aad(token)) => ("aad", token.clone()),
            (Self::EmulatorKey(key), Authorization::Master) => {
                let payload = format!(
                    "{}\n{resource_type}\n{resource_id}\n{}\n\n",
                    method.as_str().to_ascii_lowercase(),
                    date.to_ascii_lowercase(),
                );
                (
                    "master",
                    STANDARD.encode(ring::hmac::sign(key, payload.as_bytes())),
                )
            }
            _ => return Err(credential("Cosmos DB authorization is inconsistent")),
        };
        let serialized = format!("type={kind}&ver=1.0&sig={signature}");
        let mut encoded = Url::parse("http://localhost/").expect("fixed URL");
        encoded
            .query_pairs_mut()
            .append_pair("authorization", &serialized);
        let encoded = encoded
            .query()
            .and_then(|query| query.strip_prefix("authorization="))
            .expect("authorization query pair added");
        let mut header = HeaderValue::from_str(encoded)
            .map_err(|_| credential("could not encode Cosmos DB authorization"))?;
        header.set_sensitive(true);
        Ok(header)
    }
}

fn is_loopback_host(endpoint: &Url) -> bool {
    endpoint.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

fn managed_request(
    client: &Client,
    endpoint: &Url,
    platform_header: Option<&HeaderValue>,
    client_id: Option<&str>,
) -> RequestBuilder {
    let request = client
        .get(endpoint.clone())
        .query(&[("resource", RESOURCE)]);
    let request = match platform_header {
        Some(header) => request
            .header("X-IDENTITY-HEADER", header.clone())
            .query(&[("api-version", "2019-08-01")]),
        None => request
            .header("Metadata", "true")
            .query(&[("api-version", "2018-02-01")]),
    };
    match client_id {
        Some(id) => request.query(&[("client_id", id)]),
        None => request,
    }
}

fn workload_request(
    client: &Client,
    endpoint: &Url,
    client_id: &str,
    assertion: &str,
) -> RequestBuilder {
    client.post(endpoint.clone()).form(&[
        ("client_id", client_id),
        ("scope", SCOPE),
        ("grant_type", "client_credentials"),
        (
            "client_assertion_type",
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        ),
        ("client_assertion", assertion),
    ])
}

fn required_env(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| credential(format!("{name} is required for Cosmos DB identity")))
}

fn credential(message: impl Into<String>) -> Refusal {
    Refusal::invalid("credential_unresolved", message)
}

pub(crate) fn resource_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) struct Transport {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
    pub(crate) container: Url,
    pub(crate) container_link: String,
    pub(crate) partition_key: Option<HeaderValue>,
}

#[derive(Serialize)]
pub(crate) struct Query {
    pub(crate) query: String,
    pub(crate) parameters: Vec<Parameter>,
    #[serde(skip)]
    pub(crate) composite_index: Option<String>,
    #[serde(skip)]
    pub(crate) consistency: Option<&'static str>,
    #[serde(skip)]
    pub(crate) optimistic_direct: bool,
}

#[derive(Serialize)]
pub(crate) struct Parameter {
    pub(crate) name: String,
    pub(crate) value: serde_json::Value,
}

pub(crate) struct Page {
    pub(crate) bytes: Vec<u8>,
    pub(crate) continuation: Option<HeaderValue>,
    pub(crate) session: Option<HeaderValue>,
    pub(crate) requires_distribution: bool,
}

impl Transport {
    pub(crate) async fn metadata(&self, authorization: &Authorization) -> Result<Vec<u8>> {
        let response = self.send(authorization, None).await?;
        limited_body(response, 1024 * 1024).await
    }

    pub(crate) async fn page(
        &self,
        authorization: &Authorization,
        query: &Query,
        count: u64,
        continuation: Option<&HeaderValue>,
        session: Option<&HeaderValue>,
        max_bytes: u64,
    ) -> Result<Page> {
        let response = self
            .send(authorization, Some((query, count, continuation, session)))
            .await?;
        let continuation = response
            .headers()
            .get("x-ms-continuation")
            .filter(|value| !value.is_empty())
            .map(sensitive);
        let session = response
            .headers()
            .get("x-ms-session-token")
            .filter(|value| !value.is_empty())
            .map(sensitive);
        let requires_distribution = match response
            .headers()
            .get("x-ms-cosmos-query-requiresdistribution")
        {
            None => false,
            Some(value) if value.as_bytes().eq_ignore_ascii_case(b"true") => true,
            Some(value) if value.as_bytes().eq_ignore_ascii_case(b"false") => false,
            Some(_) => {
                return Err(Refusal::partial_result(
                    "Cosmos DB returned an invalid query distribution marker",
                ))
            }
        };
        Ok(Page {
            bytes: limited_body(response, max_bytes).await?,
            continuation,
            session,
            requires_distribution,
        })
    }

    async fn send(
        &self,
        authorization: &Authorization,
        query_page: Option<(&Query, u64, Option<&HeaderValue>, Option<&HeaderValue>)>,
    ) -> Result<Response> {
        let (method, resource, url) = if query_page.is_some() {
            (
                Method::POST,
                "docs",
                self.container
                    .join("docs")
                    .expect("container URL ends in /"),
            )
        } else {
            let mut url = self.container.clone();
            url.path_segments_mut().expect("HTTP(S) URL").pop_if_empty();
            (Method::GET, "colls", url)
        };
        for attempt in 0..=MAX_RETRIES {
            let date = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
            let header = self.auth.header(
                authorization,
                &method,
                resource,
                &self.container_link,
                &date,
            )?;
            let mut request = self
                .client
                .request(method.clone(), url.clone())
                .header(AUTHORIZATION, header)
                .header("x-ms-date", date)
                .header("x-ms-version", API_VERSION);
            if let Some((query, count, continuation, session)) = query_page {
                request = request
                    .header("x-ms-documentdb-isquery", "true")
                    .header("x-ms-max-item-count", count)
                    .header(CONTENT_TYPE, "application/query+json")
                    .json(query);
                if let Some(consistency) = query.consistency {
                    request = request.header("x-ms-consistency-level", consistency);
                }
                if query.optimistic_direct {
                    request = request
                        .header("x-ms-documentdb-query-iscontinuationexpected", "false")
                        .header("x-ms-cosmos-query-optimisticdirectexecute", "true");
                }
                if let Some(key) = &self.partition_key {
                    request = request.header("x-ms-documentdb-partitionkey", key);
                } else {
                    request = request.header("x-ms-documentdb-query-enablecrosspartition", "true");
                }
                if let Some(continuation) = continuation {
                    request = request.header("x-ms-continuation", continuation);
                }
                if let Some(session) = session {
                    request = request.header("x-ms-session-token", session);
                }
            }
            let response = request.send().await.map_err(|_| {
                Refusal::source_unavailable("Cosmos DB transport did not return a response")
            })?;
            match response.status() {
                StatusCode::OK => return Ok(response),
                StatusCode::TOO_MANY_REQUESTS => {
                    munarium_matrix_adapter::source_metrics::COSMOS.throttled();
                    let delay = response
                        .headers()
                        .get("x-ms-retry-after-ms")
                        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
                        .map(Duration::from_millis)
                        .unwrap_or(Duration::from_millis(100));
                    if attempt == MAX_RETRIES || delay > MAX_RETRY_DELAY {
                        return Err(Refusal::source_unavailable("Cosmos DB throttled the read")
                            .with_retry_after(delay.as_millis().div_ceil(1000) as u64));
                    }
                    tokio::time::sleep(delay).await;
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(Refusal::policy_denied(
                        "Cosmos DB denied the data-plane read",
                    ));
                }
                status => {
                    let index = query_page.and_then(|(query, ..)| query.composite_index.as_deref());
                    if let Some(index) = index.filter(|_| status == StatusCode::BAD_REQUEST) {
                        if missing_composite_index(response).await {
                            return Err(Refusal::not_covered(format!(
                                "Cosmos DB requires the composite index ({index}) for this watermark read"
                            )));
                        }
                    }
                    // Upstream bodies may contain queries, values and credentials.
                    return Err(Refusal::source_unavailable(format!(
                        "Cosmos DB returned HTTP {} for the read",
                        status.as_u16()
                    )));
                }
            }
        }
        unreachable!("bounded retries return on their final attempt")
    }
}

async fn missing_composite_index(response: Response) -> bool {
    #[derive(Deserialize)]
    struct BadRequest {
        code: String,
        message: String,
    }
    let Ok(bytes) = limited_body(response, 64 * 1024).await else {
        return false;
    };
    serde_json::from_slice::<BadRequest>(&bytes).is_ok_and(|error| {
        error.code == "BadRequest"
            && error
                .message
                .contains("The order by query does not have a corresponding composite index")
    })
}

fn sensitive(value: &HeaderValue) -> HeaderValue {
    let mut value = value.clone();
    value.set_sensitive(true);
    value
}

async fn limited_body(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Refusal::source_unavailable("Cosmos DB response was interrupted"))?
    {
        if chunk.len() as u64 > limit.saturating_sub(bytes.len() as u64) {
            return Err(Refusal::result_too_large(
                "Cosmos DB response exceeds its byte limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn class_access_tokens_remain_bound_to_their_own_auth_state() {
        let client = Client::new();
        let a = Auth::class_token("fictional-token-a").unwrap();
        let b = Auth::class_token("fictional-token-b").unwrap();
        assert!(
            matches!(a.authorize(&client).await.unwrap(), Authorization::Aad(value) if value == "fictional-token-a")
        );
        assert!(
            matches!(b.authorize(&client).await.unwrap(), Authorization::Aad(value) if value == "fictional-token-b")
        );
        assert!(Auth::class_token("").is_err());
        assert!(Auth::class_token("line\nbreak").is_err());
    }

    #[test]
    fn dynamic_query_parameter_stays_out_of_statement_text() {
        let hostile = "' OR true; DELETE FROM c --";
        let parameter_name = "customer";
        let name = format!("@{parameter_name}");
        let query = Query {
            query: "SELECT c.id FROM c WHERE c.customer = @customer".into(),
            parameters: vec![Parameter {
                name,
                value: hostile.into(),
            }],
            composite_index: None,
            consistency: None,
            optimistic_direct: false,
        };
        let body = serde_json::to_value(&query).unwrap();
        assert_eq!(body["query"], query.query);
        assert!(!body["query"].as_str().unwrap().contains(hostile));
        assert_eq!(body["parameters"][0]["name"], "@customer");
        assert_eq!(body["parameters"][0]["value"], hostile);
    }

    #[test]
    fn identity_requests_use_the_cosmos_audience_and_federated_assertion() {
        munarium_matrix_adapter::install_crypto_provider();
        let client = Client::new();
        let endpoint = Url::parse(IMDS).unwrap();
        let managed = managed_request(&client, &endpoint, None, Some("fictional-client"))
            .build()
            .unwrap();
        assert_eq!(managed.method(), Method::GET);
        assert_eq!(managed.headers()["Metadata"], "true");
        assert!(managed
            .url()
            .query_pairs()
            .any(|(key, value)| key == "resource" && value == "https://cosmos.azure.com"));
        assert!(managed
            .url()
            .query_pairs()
            .any(|(key, value)| key == "client_id" && value == "fictional-client"));
        assert!(managed
            .url()
            .query_pairs()
            .any(|(key, value)| key == "api-version" && value == "2018-02-01"));
        assert!(matches!(
            Auth::managed_identity(&["169.254.169.254".into()], None, None).unwrap(),
            Auth::ManagedIdentity { endpoint, platform_header: None } if endpoint.as_str() == IMDS
        ));

        let endpoint =
            Url::parse("https://login.microsoftonline.com/example.com/oauth2/v2.0/token").unwrap();
        let workload = workload_request(
            &client,
            &endpoint,
            "fictional-client",
            "fictional-assertion",
        )
        .build()
        .unwrap();
        assert_eq!(workload.method(), Method::POST);
        assert_eq!(
            workload.headers()[CONTENT_TYPE],
            "application/x-www-form-urlencoded"
        );
        let body = std::str::from_utf8(workload.body().unwrap().as_bytes().unwrap()).unwrap();
        let form = Url::parse(&format!("http://localhost/?{body}")).unwrap();
        let pairs = form
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(pairs["scope"], "https://cosmos.azure.com/.default");
        assert_eq!(pairs["client_assertion"], "fictional-assertion");
        assert_eq!(pairs["grant_type"], "client_credentials");
        assert!(!pairs.contains_key("client_secret"));
    }

    #[tokio::test]
    async fn managed_identity_uses_the_hosted_and_imds_protocols() {
        use axum::extract::Query as QueryParams;
        use axum::http::HeaderMap;
        use axum::{routing::get, Json, Router};
        use std::collections::HashMap;

        let app = Router::new().route(
            "/identity/token",
            get(|headers: HeaderMap, QueryParams(params): QueryParams<HashMap<String, String>>| async move {
                assert_eq!(params["api-version"], "2019-08-01");
                assert_eq!(params["resource"], "https://cosmos.azure.com");
                assert_eq!(headers["x-identity-header"], "fictional-header");
                assert!(!headers.contains_key("metadata"));
                Json(serde_json::json!({"access_token": "fictional-access"}))
            }),
        ).route(
            "/metadata/identity/oauth2/token",
            get(|headers: HeaderMap, QueryParams(params): QueryParams<HashMap<String, String>>| async move {
                assert_eq!(params["api-version"], "2018-02-01");
                assert_eq!(params["resource"], "https://cosmos.azure.com");
                assert_eq!(headers["metadata"], "true");
                assert!(!headers.contains_key("x-identity-header"));
                Json(serde_json::json!({"access_token": "fictional-imds-access"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{origin}/identity/token");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        munarium_matrix_adapter::install_crypto_provider();
        let client = Client::builder().no_proxy().build().unwrap();
        let identity = Auth::managed_identity(
            &["127.0.0.1".into()],
            Some(url.clone().into()),
            Some("fictional-header".into()),
        )
        .unwrap();
        if let Auth::ManagedIdentity {
            endpoint,
            platform_header,
        } = &identity
        {
            let request = managed_request(
                &client,
                endpoint,
                platform_header.as_ref(),
                Some("fictional-client"),
            )
            .build()
            .unwrap();
            assert!(request.headers()["x-identity-header"].is_sensitive());
            assert!(!format!("{request:?}").contains("fictional-header"));
            assert!(request
                .url()
                .query_pairs()
                .any(|(key, value)| key == "client_id" && value == "fictional-client"));
        } else {
            panic!("expected hosted managed identity");
        }
        assert!(
            matches!(identity.authorize(&client).await.unwrap(), Authorization::Aad(value) if value == "fictional-access")
        );
        let imds = Auth::ManagedIdentity {
            endpoint: Url::parse(&format!("{origin}/metadata/identity/oauth2/token")).unwrap(),
            platform_header: None,
        };
        assert!(
            matches!(imds.authorize(&client).await.unwrap(), Authorization::Aad(value) if value == "fictional-imds-access")
        );
        let denied = Auth::managed_identity(
            &["169.254.169.254".into()],
            Some(url.clone().into()),
            Some("fictional-header".into()),
        )
        .err()
        .expect("the platform host must be allowlisted");
        assert_eq!(denied.code, "egress_denied");
        let incomplete =
            Auth::managed_identity(&["169.254.169.254".into()], Some(url.into()), None)
                .err()
                .expect("partial platform configuration must not fall back to IMDS");
        assert_eq!(incomplete.code, "credential_unresolved");
        server.abort();
    }

    #[test]
    fn public_dns_rejects_private_and_ipv4_mapped_loopback() {
        for address in [
            "127.0.0.1",
            "169.254.169.254",
            "::ffff:127.0.0.1",
            "fd00::1",
            "10.0.0.2",
        ] {
            assert!(!public_address(address.parse().unwrap()), "{address}");
        }
        assert!(public_address("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn a_hosted_identity_secret_requires_https_or_loopback_even_if_allowlisted() {
        for host in ["example.com", "169.254.169.254"] {
            let refusal = Auth::managed_identity(
                &[host.into()],
                Some(format!("http://{host}/identity/token").into()),
                Some("fictional-header".into()),
            )
            .err()
            .expect("cleartext off loopback must be refused");
            assert_eq!(refusal.code, "credential_unresolved");
            assert!(refusal.message.contains("HTTPS or a loopback HTTP host"));
            assert!(!format!("{refusal:?}").contains("fictional-header"));
        }
        for (scheme, host) in [
            ("https", "example.com"),
            ("http", "127.0.0.2"),
            ("http", "[::1]"),
            ("http", "localhost"),
        ] {
            assert!(Auth::managed_identity(
                &[host.into()],
                Some(format!("{scheme}://{host}/identity/token").into()),
                Some("fictional-header".into()),
            )
            .is_ok());
        }
    }

    #[test]
    fn aad_authorization_is_url_encoded_and_sensitive() {
        let auth = Auth::ManagedIdentity {
            endpoint: Url::parse(IMDS).unwrap(),
            platform_header: None,
        };
        let mut sample = String::from("fictitious");
        sample.extend(['+', '/', '=']);
        let header = auth
            .header(
                &Authorization::Aad(sample),
                &Method::POST,
                "docs",
                "dbs/A/colls/B",
                "Wed, 02 Dec 2026 00:00:00 GMT",
            )
            .unwrap();
        assert!(header.is_sensitive());
        assert!(header.to_str().unwrap().ends_with("fictitious%2B%2F%3D"));
        assert!(header
            .to_str()
            .unwrap()
            .starts_with("type%3Daad%26ver%3D1.0%26sig%3D"));
        assert!(!format!("{header:?}").contains("fictitious"));
    }

    #[test]
    fn master_authorization_signs_the_case_sensitive_parent_resource() {
        let secret = STANDARD.encode([42; 32]);
        let auth = Auth::new(AuthMode::EmulatorKey, &[], Some(&secret)).unwrap();
        let date = "Wed, 02 Dec 2026 00:00:00 GMT";
        let request = auth
            .header(
                &Authorization::Master,
                &Method::POST,
                "docs",
                "dbs/A/colls/B",
                date,
            )
            .unwrap();
        assert!(request.is_sensitive());
        let encoded = request.to_str().unwrap();
        let decoder = Url::parse(&format!("http://localhost/?value={encoded}")).unwrap();
        let decoded = decoder.query_pairs().next().unwrap().1;
        let signature = decoded.strip_prefix("type=master&ver=1.0&sig=").unwrap();
        let signature = STANDARD.decode(signature).unwrap();
        let verification = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[42; 32]);
        assert!(ring::hmac::verify(
            &verification,
            b"post\ndocs\ndbs/A/colls/B\nwed, 02 dec 2026 00:00:00 gmt\n\n",
            &signature
        )
        .is_ok());
    }
}
