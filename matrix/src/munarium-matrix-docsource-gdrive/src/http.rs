// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::BTreeSet,
    time::{Duration, SystemTime},
};

use munarium_matrix_docsource::{http::EgressPolicy, DocError, Result};
use reqwest::{
    header::{HeaderValue, RETRY_AFTER},
    Client, RequestBuilder, Response, StatusCode, Url,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;

pub(crate) const META_LIMIT: u64 = 4 * 1024 * 1024;
pub(crate) const TOKEN_PATH: &str = "/computeMetadata/v1/instance/service-accounts/default/token";
pub(crate) const METADATA_IP: &str = "169.254.169.254";
pub(crate) const METADATA_HOST: &str = "metadata.google.internal";
const MAX_RETRIES: u8 = 3;

pub(crate) fn at(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("validated HTTP base")
        .pop_if_empty()
        .extend(segments);
    url
}

pub(crate) struct Http {
    pub client: Client,
    allow: EgressPolicy,
    metadata_hosts: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Failure {
    Auth,
    Missing,
    Gone,
    Connect,
    Source(DocError),
}

impl From<Failure> for DocError {
    fn from(value: Failure) -> Self {
        match value {
            Failure::Auth => Self::Denied,
            Failure::Missing | Failure::Gone => Self::OutOfScope,
            Failure::Connect => Self::Unavailable,
            Failure::Source(error) => error,
        }
    }
}

impl From<DocError> for Failure {
    fn from(value: DocError) -> Self {
        Self::Source(value)
    }
}

impl Http {
    pub fn new(allow_hosts: Vec<String>) -> Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .build()
            .map_err(|_| DocError::Invalid)?;
        Ok(Self {
            client,
            metadata_hosts: allow_hosts
                .iter()
                .filter(|host| {
                    host.eq_ignore_ascii_case(METADATA_HOST) || host.as_str() == METADATA_IP
                })
                .cloned()
                .collect(),
            allow: EgressPolicy::new(allow_hosts),
        })
    }

    pub fn check(&self, url: &Url, metadata: bool) -> Result<()> {
        // The shared transport allows cleartext only on loopback. The vendor
        // metadata routes are fixed exceptions with no bearer.
        if metadata
            && url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                self.metadata_hosts
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(host))
            })
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == TOKEN_PATH
        {
            return Ok(());
        }
        self.allow.check(url)
    }

    pub async fn send(
        &self,
        request: RequestBuilder,
        deadline: Instant,
        metadata: bool,
    ) -> std::result::Result<Response, Failure> {
        let mut request = request.build().map_err(|_| DocError::Invalid)?;
        self.check(request.url(), metadata)?;
        // Callers issue read requests and credential exchanges. Both can be
        // retried on transport failures and the documented transient statuses.
        for attempt in 0..=MAX_RETRIES {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DocError::Unavailable.into());
            }
            *request.timeout_mut() = Some(remaining);
            let (error, delay) = match self
                .client
                .execute(request.try_clone().ok_or(DocError::Invalid)?)
                .await
            {
                Ok(response) if response.status() == StatusCode::OK => return Ok(response),
                Ok(response) => classify(response, backoff(attempt)).await?,
                Err(error) if metadata && error.is_connect() => return Err(Failure::Connect),
                Err(_) => (DocError::Unavailable, backoff(attempt)),
            };
            // Drive reads use GET. Token exchange and metadata have separate paths.
            if !metadata
                && request.method() == reqwest::Method::GET
                && matches!(error, DocError::Throttled { .. })
            {
                munarium_matrix_docsource::record_throttle();
            }
            if attempt == MAX_RETRIES || delay >= deadline.saturating_duration_since(Instant::now())
            {
                return Err(error.into());
            }
            tokio::time::sleep(delay).await;
        }
        unreachable!("bounded retry loop always returns")
    }
}

fn backoff(attempt: u8) -> Duration {
    let mut random = [0; 2];
    let jitter = SystemRandom::new()
        .fill(&mut random)
        .map_or(0, |()| u16::from_ne_bytes(random) % 1001);
    Duration::from_secs(1 << attempt) + Duration::from_millis(u64::from(jitter))
}

async fn classify(
    response: Response,
    backoff: Duration,
) -> std::result::Result<(DocError, Duration), Failure> {
    let status = response.status();
    let retry_after = response.headers().get(RETRY_AFTER).and_then(|value| {
        let value = value.to_str().ok()?.trim();
        value.parse().ok().map(Duration::from_secs).or_else(|| {
            httpdate::parse_http_date(value)
                .ok()
                .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
        })
    });
    let delay = retry_after.map_or(backoff, |value| value.max(backoff));
    if matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN) {
        let body = json::<ErrorEnvelope>(response, 64 * 1024).await.ok();
        let reasons: BTreeSet<_> = body
            .iter()
            .filter_map(|body| body.error.as_ref())
            .flat_map(|error| &error.errors)
            .filter_map(|error| error.get("reason").and_then(Value::as_str))
            .collect();
        if reasons.contains("exportSizeLimitExceeded") {
            return Err(DocError::TooLarge.into());
        }
        if status == StatusCode::FORBIDDEN
            && (reasons.contains("rateLimitExceeded") || reasons.contains("userRateLimitExceeded"))
        {
            return Ok((
                DocError::Throttled {
                    retry_after: retry_after.unwrap_or(delay),
                },
                delay,
            ));
        }
    }
    Err(match status {
        StatusCode::UNAUTHORIZED => Failure::Auth,
        StatusCode::NOT_FOUND => Failure::Missing,
        StatusCode::GONE => Failure::Gone,
        StatusCode::FORBIDDEN => DocError::Denied.into(),
        StatusCode::PAYLOAD_TOO_LARGE => DocError::TooLarge.into(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => DocError::UnsupportedMedia.into(),
        StatusCode::TOO_MANY_REQUESTS => {
            return Ok((
                DocError::Throttled {
                    retry_after: retry_after.unwrap_or(delay),
                },
                delay,
            ))
        }
        StatusCode::INTERNAL_SERVER_ERROR
        | StatusCode::BAD_GATEWAY
        | StatusCode::SERVICE_UNAVAILABLE
        | StatusCode::GATEWAY_TIMEOUT => return Ok((DocError::Unavailable, delay)),
        status if status.is_server_error() => DocError::Unavailable.into(),
        status if status.is_redirection() => DocError::OutOfScope.into(),
        _ => DocError::Invalid.into(),
    })
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: Option<ErrorDetails>,
}

#[derive(Deserialize)]
struct ErrorDetails {
    #[serde(default)]
    errors: Vec<Value>,
}

pub(crate) async fn bytes(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(DocError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DocError::Unavailable)? {
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(DocError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn json<T: serde::de::DeserializeOwned>(
    response: Response,
    limit: u64,
) -> Result<T> {
    serde_json::from_slice(&bytes(response, limit).await?).map_err(|_| DocError::Invalid)
}

pub(crate) fn bearer(token: &str) -> Result<HeaderValue> {
    if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(DocError::Denied);
    }
    let mut header =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| DocError::Denied)?;
    header.set_sensitive(true);
    Ok(header)
}
