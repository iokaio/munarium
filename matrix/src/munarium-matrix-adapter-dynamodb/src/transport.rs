// SPDX-License-Identifier: Apache-2.0
use crate::metadata::{read_token_file, MetadataProvider};
use chrono::{DateTime, Utc};
use munarium_matrix_adapter::Result;
use munarium_matrix_core::Refusal;
use munarium_matrix_types::{assets::EgressSpec, validate::is_dynamodb_region};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE, HOST, RETRY_AFTER},
    Client, RequestBuilder, Response, StatusCode, Url,
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    net::IpAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
    time::{Duration, SystemTime},
};
use tokio::sync::Mutex;

const CONTENT: &str = "application/x-amz-json-1.0";
const RETRIES: u32 = 3;
const MAX_RETRY_TOKENS: u32 = 500;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(25);

fn require_emulator_opt_in(test_build: bool, flag: Option<&str>) -> Result<()> {
    if test_build || flag == Some("1") {
        Ok(())
    } else {
        Err(Refusal::policy_denied(
            "DynamoDB Local requires MUNARIUM_MATRIX_DYNAMODB_LOCAL=1 for development or testing",
        ))
    }
}

// Credential-bearing structures intentionally do not implement Debug or Display.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credentials {
    access: String,
    secret: String,
    token: Option<String>,
}

impl Credentials {
    fn new(access: String, secret: String, token: Option<String>) -> Result<Self> {
        if access.is_empty()
            || !access.bytes().all(|b| b.is_ascii_alphanumeric())
            || secret.is_empty()
            || !secret.bytes().all(|b| b.is_ascii_graphic())
            || token
                .as_ref()
                .is_some_and(|t| t.is_empty() || !t.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(credential_error());
        }
        Ok(Self {
            access,
            secret,
            token,
        })
    }

    pub(crate) fn local() -> Self {
        Self::new(
            "FictionalLocalKey".into(),
            "local-emulator-only".into(),
            None,
        )
        .unwrap()
    }

    fn from_class_secret(secret: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct ClassSecret {
            access_key_id: String,
            secret_access_key: String,
            #[serde(default)]
            session_token: Option<String>,
        }
        let value: ClassSecret = serde_json::from_str(secret).map_err(|_| credential_error())?;
        Self::new(
            value.access_key_id,
            value.secret_access_key,
            value.session_token,
        )
    }
}

enum Provider {
    Static(Credentials),
    Web(Box<WebIdentity>),
    Metadata(Box<MetadataProvider>),
}

struct WebIdentity {
    url: Url,
    role: String,
    token_file: PathBuf,
    session_name: String,
    cache: Mutex<Option<SessionCredentials>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsResponse {
    assume_role_with_web_identity_result: StsResult,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsResult {
    credentials: SessionCredentials,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsError {
    error: Option<StsErrorDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsErrorDetail {
    code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct SessionCredentials {
    access_key_id: String,
    secret_access_key: String,
    #[serde(alias = "Token")]
    session_token: String,
    pub(crate) expiration: Option<DateTime<Utc>>,
}

impl Provider {
    fn from_env(
        region: &str,
        fips: bool,
        egress: &EgressSpec,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self> {
        let lookup = |name| lookup(name).filter(|value| !value.is_empty());
        let env = |name| {
            lookup(name)
                .map(|v| v.into_string().map_err(|_| credential_error()))
                .transpose()
        };
        let role = env("AWS_ROLE_ARN")?;
        let token = lookup("AWS_WEB_IDENTITY_TOKEN_FILE");
        if role.is_some() || token.is_some() {
            let role = role
                .filter(|r| !r.is_empty())
                .ok_or_else(credential_error)?;
            let token_file = token
                .filter(|t| !t.is_empty())
                .ok_or_else(credential_error)?
                .into();
            let session_name =
                env("AWS_ROLE_SESSION_NAME")?.unwrap_or_else(|| "munarium-matrix".into());
            if !(2..=64).contains(&session_name.len())
                || !session_name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_+=,.@-".contains(&byte))
            {
                return Err(credential_error());
            }
            let url = aws_endpoint("sts", region, fips, egress)?;
            return Ok(Self::Web(Box::new(WebIdentity {
                url,
                role,
                token_file,
                session_name,
                cache: Mutex::new(None),
            })));
        }
        let container_url = if let Some(relative) = env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")? {
            Some(MetadataProvider::ecs_url(&relative)?)
        } else {
            env("AWS_CONTAINER_CREDENTIALS_FULL_URI")?
        };
        if let Some(url) = container_url {
            let token_file = lookup("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE").map(PathBuf::from);
            let token = if token_file.is_none() {
                env("AWS_CONTAINER_AUTHORIZATION_TOKEN")?
            } else {
                None
            };
            return Ok(Self::Metadata(Box::new(MetadataProvider::container(
                &url, egress, token_file, token,
            )?)));
        }
        let access = env("AWS_ACCESS_KEY_ID")?;
        let secret = env("AWS_SECRET_ACCESS_KEY")?;
        let token = env("AWS_SESSION_TOKEN")?;
        if access.is_some() || secret.is_some() || token.is_some() {
            return Ok(Self::Static(Credentials::new(
                access.ok_or_else(credential_error)?,
                secret.ok_or_else(credential_error)?,
                token,
            )?));
        }
        if env("AWS_EC2_METADATA_DISABLED")?.is_some_and(|value| value.eq_ignore_ascii_case("true"))
        {
            return Err(credential_error());
        }
        Ok(Self::Metadata(Box::new(MetadataProvider::imds(
            egress,
            env("AWS_EC2_METADATA_SERVICE_ENDPOINT")?.as_deref(),
            env("AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE")?.as_deref(),
        )?)))
    }
}

pub(crate) fn credential_error() -> Refusal {
    Refusal::invalid(
        "credential_unresolved",
        "DynamoDB AWS credentials could not be resolved",
    )
}

impl WebIdentity {
    async fn credentials(
        &self,
        client: &Client,
        rejected: Option<&Credentials>,
    ) -> Result<Credentials> {
        let mut cache = self.cache.lock().await;
        if let Some(credentials) = usable_cached(cache.as_ref(), rejected)? {
            return Ok(credentials);
        }
        for _ in 0..2 {
            let token = read_token_file(&self.token_file).await?;
            if let Some(fresh) = self.exchange(client, &token).await? {
                let credentials = fresh.credentials()?;
                *cache = Some(fresh);
                return Ok(credentials);
            }
        }
        Err(credential_error())
    }

    async fn exchange(&self, client: &Client, token: &str) -> Result<Option<SessionCredentials>> {
        let request = client.post(self.url.clone()).form(&[
            ("Action", "AssumeRoleWithWebIdentity"),
            ("Version", "2011-06-15"),
            ("RoleArn", &self.role),
            ("RoleSessionName", &self.session_name),
            ("WebIdentityToken", token),
        ]);
        let Some(bytes) = credential_response(request, 128 * 1024, true).await? else {
            return Ok(None);
        };
        let response: StsResponse =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| credential_error())?;
        Ok(Some(
            response.assume_role_with_web_identity_result.credentials,
        ))
    }
}

impl SessionCredentials {
    pub(crate) fn credentials(&self) -> Result<Credentials> {
        if self
            .expiration
            .is_some_and(|expiration| expiration <= Utc::now())
        {
            return Err(credential_error());
        }
        Credentials::new(
            self.access_key_id.clone(),
            self.secret_access_key.clone(),
            Some(self.session_token.clone()),
        )
    }
}

pub(crate) fn usable_cached(
    cache: Option<&SessionCredentials>,
    rejected: Option<&Credentials>,
) -> Result<Option<Credentials>> {
    let credentials = cache
        .filter(|session| {
            session
                .expiration
                .is_some_and(|expires| expires > Utc::now() + chrono::TimeDelta::seconds(60))
        })
        .map(SessionCredentials::credentials)
        .transpose()?;
    Ok(credentials.filter(|credentials| rejected != Some(credentials)))
}

fn aws_endpoint(service: &str, region: &str, fips: bool, egress: &EgressSpec) -> Result<Url> {
    if !is_dynamodb_region(region) {
        return Err(Refusal::not_covered(
            "DynamoDB region is outside the supported AWS partitions",
        ));
    }
    let domain = if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    let gov = matches!(region, "us-gov-east-1" | "us-gov-west-1");
    if fips
        && !gov
        && !matches!(
            region,
            "us-east-1" | "us-east-2" | "us-west-1" | "us-west-2" | "ca-central-1" | "ca-west-1"
        )
    {
        return Err(Refusal::not_covered(format!(
            "AWS region '{region}' has no supported FIPS endpoint"
        )));
    }
    // The regional GovCloud STS endpoint is already the FIPS variant.
    let suffix = if fips && !(gov && service == "sts") {
        "-fips"
    } else {
        ""
    };
    checked_endpoint(
        &format!("https://{service}{suffix}.{region}.{domain}/"),
        egress,
    )
}

pub(crate) struct Transport {
    region: String,
    url: Url,
    host: String,
    client: Client,
    provider: Result<Provider>,
    pub(crate) metrics: &'static munarium_matrix_adapter::source_metrics::SourceMetrics,
    retry_quota: AtomicU32,
    emulator: bool,
    class_bound: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Describe,
    Scan,
    ExecuteStatement,
}

#[derive(Debug)]
pub(crate) enum CallError {
    TableNotFound(String),
    Refused(Refusal),
}

impl From<Refusal> for CallError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<CallError> for Refusal {
    fn from(error: CallError) -> Self {
        match error {
            CallError::TableNotFound(table) => {
                Refusal::not_covered(format!("DynamoDB table '{table}' was not found"))
            }
            CallError::Refused(refusal) => refusal,
        }
    }
}

impl Operation {
    fn target(self) -> &'static str {
        match self {
            Self::Describe => "DynamoDB_20120810.DescribeTable",
            Self::Scan => "DynamoDB_20120810.Scan",
            Self::ExecuteStatement => "DynamoDB_20120810.ExecuteStatement",
        }
    }
}

impl Transport {
    pub(crate) fn aws(region: &str, fips: bool, egress: &EgressSpec) -> Result<Self> {
        let url = aws_endpoint("dynamodb", region, fips, egress)?;
        // Keep the transport available for capability refusals. A source call
        // still requires the configured provider to resolve successfully.
        let provider = Provider::from_env(region, fips, egress, |name| std::env::var_os(name));
        Self::new(region, url, egress, provider)
    }

    fn new(
        region: &str,
        url: Url,
        egress: &EgressSpec,
        provider: Result<Provider>,
    ) -> Result<Self> {
        munarium_matrix_adapter::install_crypto_provider();
        let host = url.authority();
        let builder = Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(15))
            .dns_resolver(Arc::new(EgressDns(egress.allow_private_ranges)));
        Ok(Self {
            region: region.into(),
            host: host.into(),
            url,
            client: builder.build().map_err(|_| {
                Refusal::source_unavailable("cannot initialize DynamoDB HTTP transport")
            })?,
            provider,
            metrics: &munarium_matrix_adapter::source_metrics::DYNAMODB,
            retry_quota: AtomicU32::new(MAX_RETRY_TOKENS),
            emulator: false,
            class_bound: false,
        })
    }

    /// DynamoDB Local uses fictional credentials and cannot reach a non-loopback host.
    pub(crate) fn emulator(region: &str, raw: &str, egress: &EgressSpec) -> Result<Self> {
        let flag = std::env::var("MUNARIUM_MATRIX_DYNAMODB_LOCAL").ok();
        require_emulator_opt_in(cfg!(test), flag.as_deref())?;
        let url = Url::parse(raw)
            .map_err(|_| Refusal::policy_denied("invalid DynamoDB Local endpoint"))?;
        let host = check_endpoint_host(&url, egress)?;
        if !raw.starts_with("http://127.0.0.1:")
            || !egress.allow_private_ranges
            || host != "127.0.0.1"
            || url.scheme() != "http"
            || url.port().is_none()
            || url.path() != "/"
            || url.query().is_some()
        {
            return Err(Refusal::policy_denied(
                "DynamoDB Local requires an allowlisted loopback HTTP origin with a port",
            ));
        }
        let mut transport = Self::new(
            region,
            url,
            egress,
            Ok(Provider::Static(Credentials::local())),
        )?;
        transport.emulator = true;
        Ok(transport)
    }

    /// A class gets a separate client, credential provider and retry quota.
    pub(crate) fn for_class(
        region: &str,
        fips: bool,
        emulator_endpoint: Option<&str>,
        egress: &EgressSpec,
        secret: &str,
    ) -> Result<Self> {
        let credentials = Credentials::from_class_secret(secret)?;
        let mut transport = if let Some(endpoint) = emulator_endpoint {
            if fips {
                return Err(Refusal::not_covered(
                    "DynamoDB Local cannot use the AWS FIPS endpoint",
                ));
            }
            let mut transport = Self::emulator(region, endpoint, egress)?;
            transport.provider = Ok(Provider::Static(credentials));
            transport
        } else {
            let url = aws_endpoint("dynamodb", region, fips, egress)?;
            Self::new(region, url, egress, Ok(Provider::Static(credentials)))?
        };
        transport.class_bound = true;
        Ok(transport)
    }

    #[cfg(test)]
    pub(crate) fn local(url: &str, egress: &EgressSpec) -> Result<Self> {
        let url = checked_endpoint(url, egress)?;
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        Self::new(
            "us-east-1",
            url,
            egress,
            Ok(Provider::Static(Credentials::local())),
        )
    }

    pub(crate) fn principal(&self) -> &'static str {
        if self.class_bound {
            return "dynamodb-class-credential";
        }
        if self.emulator {
            return "dynamodb-local";
        }
        match self.provider {
            Ok(Provider::Static(_)) => "aws-environment",
            Ok(Provider::Web(_)) => "aws-web-identity",
            Ok(Provider::Metadata(ref metadata)) => metadata.principal(),
            Err(_) => "aws-unresolved",
        }
    }

    pub(crate) async fn credentials(&self) -> Result<Credentials> {
        self.resolve_credentials(None).await
    }

    async fn resolve_credentials(&self, rejected: Option<&Credentials>) -> Result<Credentials> {
        match self.provider.as_ref().map_err(Clone::clone)? {
            Provider::Static(c) if rejected.is_none() => Ok(c.clone()),
            Provider::Static(_) => Err(credential_error()),
            Provider::Web(w) => w.credentials(&self.client, rejected).await,
            Provider::Metadata(metadata) => metadata.credentials(&self.client, rejected).await,
        }
    }

    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        operation: Operation,
        request: &Value,
        credentials: &Credentials,
        max_bytes: usize,
    ) -> std::result::Result<(T, usize), CallError> {
        let table = request
            .get("TableName")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        let body = serde_json::to_vec(request)
            .map_err(|_| Refusal::not_covered("invalid DynamoDB request"))?;
        let mut credentials = credentials.clone();
        let mut refreshed = false;
        let mut last_retry_cost = 1;
        for attempt in 0..=RETRIES {
            let headers = signed_headers(
                &self.host,
                &self.region,
                operation.target(),
                &body,
                &credentials,
            )?;
            let sent = self
                .client
                .post(self.url.clone())
                .headers(headers)
                .body(body.clone())
                .send()
                .await;
            let response = match sent {
                Ok(response) => response,
                Err(error) => {
                    if retryable_io(&error) {
                        if let Some(cost) = self
                            .wait_to_retry(attempt, RetryKind::Transient, &RetryHints::default())
                            .await?
                        {
                            last_retry_cost = cost;
                            continue;
                        }
                    }
                    let refusal = if error.is_timeout() {
                        Refusal::deadline_exceeded("DynamoDB HTTP request timed out")
                    } else {
                        Refusal::source_unavailable("DynamoDB HTTP request failed")
                    };
                    return Err(refusal.into());
                }
            };
            let status = response.status();
            if status.is_success() {
                let bytes = match read_bytes(response, max_bytes).await {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        if error.code == "partial_result" {
                            if let Some(cost) = self
                                .wait_to_retry(
                                    attempt,
                                    RetryKind::Transient,
                                    &RetryHints::default(),
                                )
                                .await?
                            {
                                last_retry_cost = cost;
                                continue;
                            }
                        }
                        return Err(error.into());
                    }
                };
                let decoded = serde_json::from_slice(&bytes).map_err(|_| {
                    Refusal::partial_result("DynamoDB returned an invalid response")
                })?;
                let _ =
                    self.retry_quota
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |tokens| {
                            Some((tokens + last_retry_cost).min(MAX_RETRY_TOKENS))
                        });
                return Ok((decoded, bytes.len()));
            }
            let hints = RetryHints::from_headers(response.headers(), SystemTime::now());
            let code = error_code(response).await;
            match code.as_deref() {
                Some("ResourceNotFound" | "ResourceNotFoundException") => {
                    return Err(CallError::TableNotFound(table.into()));
                }
                Some(
                    "ExpiredToken"
                    | "ExpiredTokenException"
                    | "UnrecognizedClient"
                    | "UnrecognizedClientException",
                ) => {
                    if attempt == RETRIES || refreshed {
                        return Err(credential_error().into());
                    }
                    credentials = self.resolve_credentials(Some(&credentials)).await?;
                    refreshed = true;
                    continue;
                }
                Some(
                    "InvalidSignature"
                    | "InvalidSignatureException"
                    | "SignatureDoesNotMatch"
                    | "IncompleteSignature"
                    | "IncompleteSignatureException"
                    | "MissingAuthenticationToken"
                    | "MissingAuthenticationTokenException",
                ) => return Err(credential_error().into()),
                Some("AccessDenied" | "AccessDeniedException") => {
                    return Err(table_denied(table).into());
                }
                None if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                    return Err(table_denied(table).into());
                }
                _ => {}
            }
            let unavailable =
                Refusal::source_unavailable(format!("DynamoDB returned HTTP {}", status.as_u16()));
            let Some(kind) = RetryKind::classify(status, code.as_deref()) else {
                return Err(unavailable.into());
            };
            if matches!(kind, RetryKind::Throttle) {
                self.metrics.throttled();
            }
            match self.wait_to_retry(attempt, kind, &hints).await? {
                Some(cost) => last_retry_cost = cost,
                None => {
                    let after = hints.delay(Duration::from_secs(1));
                    let refusal = unavailable.with_retry_after(
                        after
                            .as_secs()
                            .saturating_add(u64::from(after.subsec_nanos() != 0)),
                    );
                    return Err(refusal.into());
                }
            }
        }
        unreachable!("the last attempt always returns")
    }

    async fn wait_to_retry(
        &self,
        attempt: u32,
        kind: RetryKind,
        hints: &RetryHints,
    ) -> Result<Option<u32>> {
        let cost = match kind {
            RetryKind::Transient => 14,
            RetryKind::Throttle => 5,
        };
        if attempt == RETRIES
            || hints.http.is_some_and(|delay| delay > MAX_RETRY_DELAY)
            || self
                .retry_quota
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |tokens| {
                    tokens.checked_sub(cost)
                })
                .is_err()
        {
            return Ok(None);
        }
        tokio::time::sleep(hints.delay(backoff(kind, attempt)?)).await;
        Ok(Some(cost))
    }
}

fn table_denied(table: &str) -> Refusal {
    Refusal::policy_denied(format!("AWS denied access to DynamoDB table '{table}'"))
}

async fn error_code(response: Response) -> Option<String> {
    let header = response
        .headers()
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body: Option<Value> = read_bytes(response, 64 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let code = body
        .as_ref()
        .and_then(|body| {
            ["__type", "code", "Code"].iter().find_map(|key| {
                body.get(key)
                    .and_then(Value::as_str)
                    .and_then(normalized_error_code)
            })
        })
        .or_else(|| header.as_deref().and_then(normalized_error_code));
    code.map(str::to_owned)
}

fn normalized_error_code(raw: &str) -> Option<&str> {
    let kind = raw.split_once(':').map_or(raw, |(kind, _)| kind);
    let name = kind.rsplit_once('#').map_or(kind, |(_, name)| name).trim();
    (!name.is_empty()).then_some(name)
}

fn retryable_io(error: &reqwest::Error) -> bool {
    error.is_timeout() || error.is_connect() || error.is_request() || error.is_body()
}

#[derive(Clone, Copy)]
enum RetryKind {
    Transient,
    Throttle,
}

impl RetryKind {
    fn classify(status: StatusCode, code: Option<&str>) -> Option<Self> {
        match code {
            Some(
                "ProvisionedThroughputExceededException"
                | "ThrottlingException"
                | "Throttling"
                | "ThrottledException"
                | "RequestThrottledException"
                | "RequestThrottled"
                | "RequestLimitExceeded"
                | "LimitExceededException"
                | "TooManyRequestsException"
                | "TransactionInProgressException"
                | "PriorRequestNotComplete"
                | "EC2ThrottledException"
                | "SlowDown"
                | "BandwidthLimitExceeded",
            ) => Some(Self::Throttle),
            Some(
                "ValidationException"
                | "ResourceNotFoundException"
                | "AccessDenied"
                | "AccessDeniedException",
            ) => None,
            Some(
                "InternalServerError"
                | "InternalError"
                | "ServiceUnavailable"
                | "ServiceUnavailableException"
                | "ItemCollectionSizeLimitExceededException"
                | "ReplicatedWriteConflictException"
                | "RequestTimeout"
                | "RequestTimeoutException"
                | "IDPCommunicationError",
            ) => Some(Self::Transient),
            _ if status == StatusCode::TOO_MANY_REQUESTS => Some(Self::Throttle),
            _ if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                Some(Self::Transient)
            }
            _ => None,
        }
    }
}

pub(crate) async fn credential_response(
    request: RequestBuilder,
    limit: usize,
    sts: bool,
) -> Result<Option<Vec<u8>>> {
    for retry in 0..3 {
        let response = request
            .try_clone()
            .ok_or_else(credential_error)?
            .send()
            .await;
        let (kind, hints) = match response {
            Ok(response) if response.status().is_success() => {
                match read_bytes(response, limit).await {
                    Ok(bytes) => return Ok(Some(bytes)),
                    Err(error) if error.code == "partial_result" => {
                        (Some(RetryKind::Transient), RetryHints::default())
                    }
                    Err(_) => return Err(credential_error()),
                }
            }
            Ok(response) => {
                let status = response.status();
                let hints = RetryHints::from_headers(response.headers(), SystemTime::now());
                let code = if sts {
                    read_bytes(response, limit)
                        .await
                        .ok()
                        .and_then(|body| {
                            quick_xml::de::from_reader::<_, StsError>(body.as_slice()).ok()
                        })
                        .and_then(|envelope| envelope.error?.code)
                } else {
                    None
                };
                if sts
                    && matches!(
                        code.as_deref(),
                        Some(
                            "ExpiredToken"
                                | "ExpiredTokenException"
                                | "InvalidIdentityToken"
                                | "InvalidIdentityTokenException"
                        )
                    )
                {
                    return Ok(None);
                }
                if status == StatusCode::HTTP_VERSION_NOT_SUPPORTED {
                    return Err(credential_error());
                }
                (RetryKind::classify(status, code.as_deref()), hints)
            }
            Err(error) if retryable_io(&error) => {
                (Some(RetryKind::Transient), RetryHints::default())
            }
            Err(_) => return Err(credential_error()),
        };
        let Some(kind) =
            kind.filter(|_| retry < 2 && hints.http.is_none_or(|delay| delay <= MAX_RETRY_DELAY))
        else {
            return Err(credential_error());
        };
        tokio::time::sleep(hints.delay(backoff(kind, retry).map_err(|_| credential_error())?))
            .await;
    }
    unreachable!("the last attempt always returns")
}

fn backoff(kind: RetryKind, attempt: u32) -> Result<Duration> {
    let base_ms = match kind {
        RetryKind::Transient => 25,
        RetryKind::Throttle => 1000,
    };
    let cap = (base_ms << attempt).min(20_000);
    let mut random = [0; 4];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| Refusal::source_unavailable("DynamoDB retry jitter unavailable"))?;
    Ok(Duration::from_millis(u64::from(
        u32::from_be_bytes(random) % (cap + 1),
    )))
}

#[derive(Default)]
struct RetryHints {
    http: Option<Duration>,
    aws: Option<Duration>,
}

impl RetryHints {
    fn from_headers(headers: &HeaderMap, now: SystemTime) -> Self {
        let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let http = header(RETRY_AFTER.as_str()).and_then(|value| {
            let value = value.trim();
            value
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(value)
                        .ok()
                        .map(|date| date.duration_since(now).unwrap_or_default())
                })
        });
        let aws = header("x-amz-retry-after")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(Duration::from_millis);
        Self { http, aws }
    }

    fn delay(&self, backoff: Duration) -> Duration {
        let aws_delay = self
            .aws
            .unwrap_or_default()
            .min(backoff + Duration::from_secs(5));
        backoff.max(aws_delay).max(self.http.unwrap_or_default())
    }
}

pub(crate) async fn read_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Refusal::result_too_large(
            "DynamoDB response exceeds the batch byte limit",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Refusal::partial_result("incomplete DynamoDB HTTP response"))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(Refusal::result_too_large(
                "DynamoDB response exceeds the batch byte limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn checked_endpoint(raw: &str, egress: &EgressSpec) -> Result<Url> {
    let url =
        Url::parse(raw).map_err(|_| Refusal::policy_denied("invalid DynamoDB AWS endpoint"))?;
    let host = check_endpoint_host(&url, egress)?;
    if url.path() != "/"
        || url.query().is_some()
        || (url.scheme() != "https" && !(cfg!(test) && host == "127.0.0.1"))
    {
        return Err(Refusal::policy_denied(
            "AWS endpoint is outside the DynamoDB egress policy",
        ));
    }
    Ok(url)
}

pub(crate) fn check_endpoint_host<'a>(url: &'a Url, egress: &EgressSpec) -> Result<&'a str> {
    let host = url
        .host_str()
        .filter(|host| egress.allow_hosts.iter().any(|allowed| allowed == host))
        .ok_or_else(|| {
            Refusal::policy_denied("AWS endpoint is outside the DynamoDB egress allowlist")
        })?;
    if url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || (!egress.allow_private_ranges
            && host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| !public(ip)))
    {
        return Err(Refusal::policy_denied(
            "AWS endpoint is outside the DynamoDB egress policy",
        ));
    }
    Ok(host)
}

struct EgressDns(bool);

impl Resolve for EgressDns {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_private_ranges = self.0;
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| {
                    if name.as_str() == "localhost" {
                        allow_private_ranges && addr.ip().is_loopback()
                    } else {
                        allow_private_ranges || public(addr.ip())
                    }
                })
                .collect::<Vec<_>>();
            if addresses.is_empty() {
                return Err(
                    std::io::Error::other("DynamoDB egress DNS has no permitted address").into(),
                );
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            a != 0
                && a < 224
                && !(a == 100 && (64..128).contains(&b))
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
        }
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || ip.segments()[0] & 0xe000 == 0x2000,
            |ip| public(IpAddr::V4(ip)),
        ),
    }
}

fn signed_headers(
    host: &str,
    region: &str,
    target: &str,
    body: &[u8],
    credentials: &Credentials,
) -> Result<HeaderMap> {
    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let mut signed = BTreeMap::from([
        ("content-type", CONTENT),
        ("host", host),
        ("x-amz-date", &timestamp),
        ("x-amz-target", target),
    ]);
    if let Some(token) = &credentials.token {
        signed.insert("x-amz-security-token", token);
    }
    let (names, signature) = sign(
        region,
        "dynamodb",
        &timestamp,
        &signed,
        body,
        &credentials.secret,
    );
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}/{region}/dynamodb/aws4_request, SignedHeaders={names}, Signature={signature}",
        credentials.access, &timestamp[..8],
    );
    let mut headers = HeaderMap::new();
    for (name, value) in signed {
        let mut value = HeaderValue::from_str(value).map_err(|_| credential_error())?;
        value.set_sensitive(name == "x-amz-security-token");
        headers.insert(HeaderName::from_static(name), value);
    }
    debug_assert!(headers.contains_key(HOST) && headers.contains_key(CONTENT_TYPE));
    let mut authorization =
        HeaderValue::from_str(&authorization).map_err(|_| credential_error())?;
    authorization.set_sensitive(true);
    headers.insert(AUTHORIZATION, authorization);
    Ok(headers)
}

/// Fixed POST / with an empty query. The callers supply unique, already
/// normalized header names and single-valued ASCII headers.
fn sign(
    region: &str,
    service: &str,
    timestamp: &str,
    headers: &BTreeMap<&str, &str>,
    body: &[u8],
    secret: &str,
) -> (String, String) {
    let date = &timestamp[..8];
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let names = headers.keys().copied().collect::<Vec<_>>().join(";");
    let mut canonical = String::from("POST\n/\n\n");
    for (name, value) in headers {
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(value);
        canonical.push('\n');
    }
    canonical.push_str(&format!("\n{names}\n{}", hex::encode(Sha256::digest(body))));
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes())),
    );
    let mac = |key: &[u8], message: &str| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), message.as_bytes())
    };
    let date_key = mac(format!("AWS4{secret}").as_bytes(), date);
    let region_key = mac(date_key.as_ref(), region);
    let service_key = mac(region_key.as_ref(), service);
    let signing_key = mac(service_key.as_ref(), "aws4_request");
    let signature = mac(signing_key.as_ref(), &to_sign);
    (names, hex::encode(signature.as_ref()))
}

#[cfg(test)]
pub(crate) async fn seed_local(url: &str, target: &str, body: Value) -> bool {
    let url = Url::parse(url).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    let host = url.authority();
    let body = serde_json::to_vec(&body).unwrap();
    let headers = signed_headers(host, "us-east-1", target, &body, &Credentials::local()).unwrap();
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .post(url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };

    #[test]
    fn emulator_requires_explicit_development_opt_in() {
        assert_eq!(
            require_emulator_opt_in(false, None).unwrap_err().code,
            "policy_denied"
        );
        assert!(require_emulator_opt_in(false, Some("true")).is_err());
        assert!(require_emulator_opt_in(false, Some("1")).is_ok());
        assert!(require_emulator_opt_in(true, None).is_ok());
    }

    #[test]
    fn class_secret_accepts_a_session_token_without_exposing_it() {
        let secret = serde_json::json!({
            "accessKeyId": "FixtureSessionKey",
            "secretAccessKey": "local-only-session",
            "sessionToken": "fictional-session-token"
        })
        .to_string();
        let credentials = Credentials::from_class_secret(&secret).unwrap();
        let headers = signed_headers(
            "127.0.0.1:8000",
            "us-east-1",
            Operation::ExecuteStatement.target(),
            b"{}",
            &credentials,
        )
        .unwrap();
        assert!(headers["authorization"].is_sensitive());
        assert!(headers["x-amz-security-token"].is_sensitive());
        assert_eq!(headers["x-amz-security-token"], "fictional-session-token");
        assert!(Credentials::from_class_secret(
            r#"{"accessKeyId":"FixtureKey","secretAccessKey":"local-only","unexpected":true}"#
        )
        .is_err());
    }

    #[test]
    fn regional_endpoints_match_supported_partitions_and_fips_variants() {
        let endpoints = [
            (
                "us-east-1",
                false,
                "dynamodb.us-east-1.amazonaws.com",
                "sts.us-east-1.amazonaws.com",
            ),
            (
                "cn-north-1",
                false,
                "dynamodb.cn-north-1.amazonaws.com.cn",
                "sts.cn-north-1.amazonaws.com.cn",
            ),
            (
                "us-gov-west-1",
                false,
                "dynamodb.us-gov-west-1.amazonaws.com",
                "sts.us-gov-west-1.amazonaws.com",
            ),
            (
                "us-east-1",
                true,
                "dynamodb-fips.us-east-1.amazonaws.com",
                "sts-fips.us-east-1.amazonaws.com",
            ),
            (
                "ca-west-1",
                true,
                "dynamodb-fips.ca-west-1.amazonaws.com",
                "sts-fips.ca-west-1.amazonaws.com",
            ),
            (
                "us-gov-west-1",
                true,
                "dynamodb-fips.us-gov-west-1.amazonaws.com",
                "sts.us-gov-west-1.amazonaws.com",
            ),
        ];
        for (region, fips, dynamo, sts) in endpoints {
            let policy = EgressSpec {
                allow_hosts: vec![dynamo.into(), sts.into()],
                allow_private_ranges: false,
            };
            assert_eq!(
                aws_endpoint("dynamodb", region, fips, &policy)
                    .unwrap()
                    .host_str(),
                Some(dynamo)
            );
            assert_eq!(
                aws_endpoint("sts", region, fips, &policy)
                    .unwrap()
                    .host_str(),
                Some(sts)
            );
        }
        for region in [
            "cn-north-1",
            "ap-south-1",
            "eusc-de-east-1",
            "us-iso-east-1",
            "us-isob-east-1",
        ] {
            assert_eq!(
                aws_endpoint("dynamodb", region, true, &EgressSpec::default())
                    .unwrap_err()
                    .code,
                "not_covered"
            );
        }
    }

    #[tokio::test]
    async fn container_full_uri_token_file_and_session_refresh_work_through_transport() {
        for error in [
            "ExpiredTokenException:detail",
            "UnrecognizedClientException:detail",
        ] {
            assert_container_refresh(error).await;
        }
    }

    async fn assert_container_refresh(error: &'static str) {
        use std::sync::atomic::AtomicUsize;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let path = root.join(format!("cv-dynamo-review-container-{}", std::process::id()));
        tokio::fs::write(&path, "fictional-file-token\n")
            .await
            .unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let gets = requests.clone();
        let router = Router::new().route("/credentials", get(move |headers: HeaderMap| {
            let gets = gets.clone();
            async move {
                assert_eq!(headers[AUTHORIZATION], "fictional-file-token");
                let serial = gets.fetch_add(1, Ordering::SeqCst);
                Json(serde_json::json!({"AccessKeyId": format!("FictionalRole{serial}"), "SecretAccessKey":"fictional-secret", "Token":format!("fictional-session-{serial}")}))
            }
        })).route("/", post(move |headers: HeaderMap| async move {
            match headers["x-amz-security-token"].to_str().unwrap() {
                "fictional-session-0" | "fictional-session-2" | "fictional-session-3" => (StatusCode::BAD_REQUEST, [("x-amzn-errortype", error)], "null"),
                "fictional-session-1" => (StatusCode::OK, [("x-amzn-errortype", "")], "{}"),
                _ => panic!("unexpected credential"),
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let egress = EgressSpec {
            allow_hosts: vec!["localhost".into(), "127.0.0.1".into()],
            allow_private_ranges: true,
        };
        let provider = Provider::from_env("us-east-1", false, &egress, |name| match name {
            "AWS_ROLE_ARN"
            | "AWS_WEB_IDENTITY_TOKEN_FILE"
            | "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI" => Some("".into()),
            "AWS_CONTAINER_CREDENTIALS_FULL_URI" => {
                Some(format!("http://localhost:{port}/credentials").into())
            }
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE" => Some(path.clone().into_os_string()),
            "AWS_CONTAINER_AUTHORIZATION_TOKEN" => Some("fictional-ignored-inline".into()),
            _ => None,
        })
        .unwrap();
        let transport = Transport::new(
            "us-east-1",
            Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
            &egress,
            Ok(provider),
        )
        .unwrap();
        let result = async {
            let credentials = transport.credentials().await?;
            let (body, _) = transport
                .call::<Value>(
                    Operation::Scan,
                    &serde_json::json!({"TableName":"Fictional"}),
                    &credentials,
                    4096,
                )
                .await?;
            let next = transport.credentials().await?;
            let repeat_error = transport
                .call::<Value>(
                    Operation::Scan,
                    &serde_json::json!({"TableName":"Fictional"}),
                    &next,
                    4096,
                )
                .await
                .unwrap_err();
            Ok::<_, Refusal>((body, next, repeat_error))
        }
        .await;
        tokio::fs::remove_file(&path).await.unwrap();
        task.abort();
        let (body, next, repeat_error) = result.unwrap();
        assert_eq!(body, serde_json::json!({}));
        assert_eq!(next.access, "FictionalRole2");
        assert_eq!(Refusal::from(repeat_error).code, "credential_unresolved");
        assert_eq!(requests.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn web_identity_credentials_reread_a_rotating_file_after_token_errors() {
        for error in ["ExpiredToken", "InvalidIdentityToken"] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
                .join(format!(
                    "cv-dynamo-review-web-{error}-{}",
                    std::process::id()
                ));
            tokio::fs::write(&path, "fictional-old").await.unwrap();
            let path_for_handler = path.clone();
            let router = Router::new().route("/", post(move |body: Bytes| {
                let path = path_for_handler.clone();
                async move {
                    let mut form = Url::parse("http://127.0.0.1/").unwrap();
                    form.set_query(Some(std::str::from_utf8(&body).unwrap()));
                    let fields = form.query_pairs().into_owned().collect::<BTreeMap<_, _>>();
                    assert_eq!(fields["RoleSessionName"], "munarium-matrix");
                    match fields["WebIdentityToken"].as_str() {
                        "fictional-old" => {
                            tokio::fs::write(path, "fictional-new").await.unwrap();
                            (StatusCode::BAD_REQUEST, format!("<ErrorResponse><Error><Code>{error}</Code></Error></ErrorResponse>"))
                        }
                        "fictional-new" => (StatusCode::OK, "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>FictionalKey</AccessKeyId><SecretAccessKey>fictional-secret</SecretAccessKey><SessionToken>fictional-session</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>".into()),
                        _ => panic!("unexpected identity token"),
                    }
                }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint =
                Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let egress = EgressSpec {
                allow_hosts: vec!["127.0.0.1".into(), "sts.us-east-1.amazonaws.com".into()],
                allow_private_ranges: true,
            };
            let provider = |session: &str| {
                Provider::from_env("us-east-1", false, &egress, |name| match name {
                    "AWS_ROLE_ARN" => Some("fictional-role".into()),
                    "AWS_WEB_IDENTITY_TOKEN_FILE" => Some(path.clone().into_os_string()),
                    "AWS_ROLE_SESSION_NAME" => Some(session.into()),
                    _ => None,
                })
            };
            assert!(
                matches!(provider("invalid role"), Err(r) if r.code == "credential_unresolved")
            );
            let Provider::Web(mut web) = provider("").unwrap() else {
                panic!("expected web identity")
            };
            web.url = endpoint.clone();
            let transport =
                Transport::new("us-east-1", endpoint, &egress, Ok(Provider::Web(web))).unwrap();
            let result = transport.credentials().await;
            tokio::fs::remove_file(path).await.unwrap();
            task.abort();
            assert_eq!(result.unwrap().token.as_deref(), Some("fictional-session"));
            assert!(
                transport.credentials().await.is_ok(),
                "temporary credentials are cached"
            );
        }
    }

    #[tokio::test]
    async fn retry_quota_charges_by_class_and_blocks_retries_when_depleted() {
        let policy = EgressSpec {
            allow_hosts: vec!["127.0.0.1".into()],
            allow_private_ranges: true,
        };
        let transport = Transport::local("http://127.0.0.1/", &policy).unwrap();
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 500);
        transport.retry_quota.store(14, Ordering::SeqCst);
        let hints = RetryHints::default();
        assert_eq!(
            transport
                .wait_to_retry(0, RetryKind::Transient, &hints)
                .await
                .unwrap(),
            Some(14)
        );
        assert!(transport
            .wait_to_retry(0, RetryKind::Throttle, &hints)
            .await
            .unwrap()
            .is_none());
        transport.retry_quota.store(5, Ordering::SeqCst);
        assert!(transport
            .wait_to_retry(RETRIES, RetryKind::Throttle, &hints)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            transport
                .wait_to_retry(0, RetryKind::Throttle, &hints)
                .await
                .unwrap(),
            Some(5)
        );
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn call_with_low_quota_refuses_a_retry_and_an_initial_success_restores_one() {
        let calls = Arc::new(AtomicU32::new(0));
        let observed = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/",
                    post(move || {
                        let observed = observed.clone();
                        async move {
                            let count = observed.fetch_add(1, Ordering::SeqCst);
                            match count {
                                0 | 2 => (StatusCode::SERVICE_UNAVAILABLE, "null"),
                                1 | 3 => (StatusCode::OK, "{}"),
                                _ => panic!("unexpected retry attempt"),
                            }
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let egress = EgressSpec {
            allow_hosts: vec!["127.0.0.1".into()],
            allow_private_ranges: true,
        };
        let transport = Transport::local(&format!("http://{address}/"), &egress).unwrap();
        let credentials = transport.credentials().await.unwrap();
        let request = serde_json::json!({"TableName":"Inventory"});
        let call = || transport.call::<Value>(Operation::Scan, &request, &credentials, 4096);
        transport.retry_quota.store(13, Ordering::SeqCst);
        assert_eq!(
            Refusal::from(call().await.unwrap_err()).code,
            "source_unavailable"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 13);
        assert!(call().await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 14);
        assert!(call().await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 14);
        task.abort();
    }

    #[tokio::test]
    async fn an_interrupted_connection_is_retried_and_a_success_returns_retry_quota() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut prefix = [0; 8];
            connection.read_exact(&mut prefix).await.unwrap();
            drop(connection);
            axum::serve(
                listener,
                Router::new().route("/", post(|| async { Json(serde_json::json!({"ok":true})) })),
            )
            .await
            .unwrap();
        });
        let policy = EgressSpec {
            allow_hosts: vec!["127.0.0.1".into()],
            allow_private_ranges: true,
        };
        let transport = Transport::local(&format!("http://{addr}/"), &policy).unwrap();
        let credentials = transport.credentials().await.unwrap();
        let (response, _) = transport
            .call::<Value>(
                Operation::Scan,
                &serde_json::json!({"TableName":"Fictional"}),
                &credentials,
                4096,
            )
            .await
            .unwrap();
        assert_eq!(response["ok"], true);
        assert_eq!(transport.retry_quota.load(Ordering::SeqCst), 500);
        task.abort();
    }

    #[test]
    fn retry_honors_http_date_and_bounds_the_aws_millisecond_hint() {
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        let backoff = Duration::from_millis(25);
        let mut headers = HeaderMap::new();
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Sun, 06 Nov 1994 08:49:39 GMT"),
        );
        headers.insert("x-amz-retry-after", HeaderValue::from_static("17"));
        assert_eq!(
            RetryHints::from_headers(&headers, now).delay(backoff),
            Duration::from_secs(2)
        );
        headers.remove(RETRY_AFTER);
        headers.insert("x-amz-retry-after", HeaderValue::from_static("8000"));
        assert_eq!(
            RetryHints::from_headers(&headers, now).delay(backoff),
            Duration::from_millis(5025)
        );
    }

    #[test]
    fn configured_web_identity_takes_precedence_and_sts_requires_its_own_host() {
        let egress = EgressSpec {
            allow_hosts: vec![
                "dynamodb.us-east-1.amazonaws.com".into(),
                "sts.us-east-1.amazonaws.com".into(),
                "169.254.170.2".into(),
                "169.254.169.254".into(),
            ],
            allow_private_ranges: true,
        };
        let mut credentials = BTreeMap::from([
            ("AWS_ACCESS_KEY_ID", "FictionalAccess"),
            ("AWS_SECRET_ACCESS_KEY", "fictional-secret"),
        ]);
        let select = |inputs: &BTreeMap<&str, &str>, egress| {
            Provider::from_env("us-east-1", false, egress, |name| {
                inputs.get(name).map(OsString::from)
            })
        };
        let denied = EgressSpec::default();
        assert!(matches!(
            select(&credentials, &egress),
            Ok(Provider::Static(_))
        ));
        credentials.insert("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/fictional");
        credentials.insert(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "https://example.com/ignored",
        );
        assert!(
            matches!(select(&credentials, &egress), Ok(Provider::Metadata(m)) if m.principal() == "aws-container-role")
        );
        assert!(matches!(select(&credentials, &denied), Err(r) if r.code == "policy_denied"));
        credentials.insert("AWS_ROLE_ARN", "fictional-role");
        assert!(
            matches!(select(&credentials, &egress), Err(r) if r.code == "credential_unresolved")
        );
        credentials.insert("AWS_WEB_IDENTITY_TOKEN_FILE", "fictional.jwt");
        assert!(matches!(
            select(&credentials, &egress),
            Ok(Provider::Web(_))
        ));
        assert!(matches!(select(&credentials, &denied), Err(r) if r.code == "policy_denied"));
        let mut no_credentials = BTreeMap::new();
        assert!(
            matches!(select(&no_credentials, &egress), Ok(Provider::Metadata(m)) if m.principal() == "aws-imdsv2-role")
        );
        assert!(matches!(select(&no_credentials, &denied), Err(r) if r.code == "policy_denied"));
        no_credentials.insert("AWS_EC2_METADATA_DISABLED", "true");
        assert!(
            matches!(select(&no_credentials, &egress), Err(r) if r.code == "credential_unresolved")
        );
    }

    #[test]
    fn signing_matches_two_aws_post_vectors() {
        // aws-c-auth's post-vanilla and post-header-value-case fixtures.
        let mut headers = BTreeMap::from([
            ("host", "example.amazonaws.com"),
            ("x-amz-date", "20150830T123600Z"),
        ]);
        let expected = [
            "5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b",
            "cdbc9802e29d2942e5e10b5bccfdd67c5f22c7c4e8ae67b53629efa58b974b7d",
        ];
        for expected in expected {
            let (_, actual) = sign(
                "us-east-1",
                "service",
                "20150830T123600Z",
                &headers,
                b"",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            );
            assert_eq!(actual, expected);
            headers.insert("my-header1", "VALUE1");
        }
    }

    #[test]
    fn signed_request_marks_session_and_authorization_headers_sensitive() {
        let creds = Credentials::new(
            "ExampleIdentifier".into(),
            "fictional-secret".into(),
            Some("fictional-session".into()),
        )
        .unwrap();
        let headers = signed_headers(
            "example.com",
            "us-east-1",
            Operation::Scan.target(),
            b"{}",
            &creds,
        )
        .unwrap();
        assert_eq!(headers["x-amz-security-token"], "fictional-session");
        let auth = &headers[AUTHORIZATION];
        assert!(auth
            .to_str()
            .unwrap()
            .contains("x-amz-security-token;x-amz-target"));
        assert!(auth.is_sensitive() && headers["x-amz-security-token"].is_sensitive());
        let debug = format!("{headers:?}");
        for secret in ["ExampleIdentifier", "fictional-secret", "fictional-session"] {
            assert!(!debug.contains(secret));
        }
    }

    #[tokio::test]
    async fn web_identity_uses_an_unsigned_query_form_and_decodes_sts_xml() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let retry = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/", post(move |headers: HeaderMap, body: Bytes| {
                let retry = retry.clone();
                async move {
                assert!(!headers.contains_key(AUTHORIZATION));
                let mut form = Url::parse("http://127.0.0.1/").unwrap();
                form.set_query(Some(std::str::from_utf8(&body).unwrap()));
                let fields = form.query_pairs().into_owned().collect::<BTreeMap<_, _>>();
                assert_eq!(fields["Action"], "AssumeRoleWithWebIdentity");
                assert_eq!(fields["Version"], "2011-06-15");
                assert_eq!(fields["RoleArn"], "fictional-role");
                assert_eq!(fields["RoleSessionName"], "fictional-session");
                if fields["WebIdentityToken"] == "fictional-jwt" && !retry.swap(true, Ordering::SeqCst) {
                    (StatusCode::BAD_REQUEST, "<ErrorResponse><Error><Code>IDPCommunicationError</Code></Error></ErrorResponse>")
                } else if fields["WebIdentityToken"] == "fictional-jwt" {
                    (StatusCode::OK, r#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>FictionalKey</AccessKeyId><SecretAccessKey>fictional-secret</SecretAccessKey><SessionToken>fictional-temporary-token</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"#)
                } else {
                    (StatusCode::BAD_REQUEST, "fictional-jwt-rejected")
                }
            }}))).await.unwrap()
        });
        let web = WebIdentity {
            url: Url::parse(&format!("http://{address}/")).unwrap(),
            role: "fictional-role".into(),
            token_file: PathBuf::new(),
            session_name: "fictional-session".into(),
            cache: Mutex::new(None),
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let creds = web
            .exchange(&client, "fictional-jwt")
            .await
            .unwrap()
            .unwrap()
            .credentials()
            .unwrap();
        assert_eq!(creds.token.as_deref(), Some("fictional-temporary-token"));
        let err = web
            .exchange(&client, "fictional-jwt-rejected")
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, "credential_unresolved");
        assert!(!format!("{err} {err:?}").contains("fictional-jwt-rejected"));
        task.abort();
    }

    #[test]
    fn signing_matches_dynamodb_json_vector_with_a_session_token() {
        // Independently computed using Python hashlib/hmac and AWS's SigV4 definition.
        let timestamp = "20150830T123600Z";
        let headers = BTreeMap::from([
            ("content-type", "application/x-amz-json-1.0"),
            ("host", "dynamodb.us-east-1.amazonaws.com"),
            ("x-amz-date", timestamp),
            ("x-amz-security-token", "fictional-session"),
            ("x-amz-target", "DynamoDB_20120810.Scan"),
        ]);
        let (names, signature) = sign(
            "us-east-1",
            "dynamodb",
            timestamp,
            &headers,
            br#"{"TableName":"Inventory","Limit":1}"#,
            "fictional-secret",
        );
        assert_eq!(
            names,
            "content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
        );
        assert_eq!(
            signature,
            "f55bda57f49cdf269355f8d6b320bb82bb7381a6d5abea5004113b8fcd7328da"
        );
    }
}
