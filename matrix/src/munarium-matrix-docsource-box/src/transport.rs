// SPDX-License-Identifier: Apache-2.0
//! Box HTTP status and error details are classified before reducing them to DocError.

use std::{
    hash::{BuildHasher, RandomState},
    time::{Duration, SystemTime},
};

use munarium_matrix_docsource::{
    http::{EgressPolicy, RetryPolicy},
    DocError, Result,
};
use reqwest::{
    header::{HeaderMap, RETRY_AFTER},
    Method, RequestBuilder, Response, StatusCode, Url,
};
use serde::{de::DeserializeOwned, Deserialize};
use tokio::time::Instant;

use crate::remaining;

#[derive(Clone)]
pub(crate) struct Transport {
    client: reqwest::Client,
    egress: EgressPolicy,
    retry: RetryPolicy,
}

impl Transport {
    pub(crate) fn new(egress: EgressPolicy, retry: RetryPolicy) -> Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .build()
            .map_err(|_| DocError::Invalid)?;
        Ok(Self {
            client,
            egress,
            retry,
        })
    }

    pub(crate) fn check(&self, url: &Url) -> Result<()> {
        self.egress.check(url)
    }

    pub(crate) fn request(&self, method: Method, endpoint: Url) -> RequestBuilder {
        self.client.request(method, endpoint)
    }

    pub(crate) async fn send(
        &self,
        request: RequestBuilder,
        deadline: Instant,
        source: bool,
    ) -> Result<Response> {
        let request = request.build().map_err(|_| DocError::Invalid)?;
        self.check(request.url())?;
        let mut attempt = 0;
        loop {
            let mut request = request.try_clone().ok_or(DocError::Invalid)?;
            *request.timeout_mut() = Some(remaining(deadline)?);
            let retry_after = match self.client.execute(request).await {
                Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
                    if source {
                        munarium_matrix_docsource::record_throttle();
                    }
                    Some(retry_after(response.headers()).unwrap_or_else(|| self.backoff(attempt)))
                }
                Ok(response) if response.status().is_server_error() => {
                    retry_after(response.headers())
                }
                Ok(response) => return Ok(response),
                Err(_) => None,
            };
            self.wait_to_retry(attempt, retry_after, deadline).await?;
            attempt += 1;
        }
    }

    pub(crate) async fn wait_to_retry(
        &self,
        attempts: u8,
        retry_after: Option<Duration>,
        deadline: Instant,
    ) -> Result<()> {
        let delay = retry_after.unwrap_or_else(|| self.backoff(attempts));
        if attempts >= self.retry.max_retries
            || delay > self.retry.max_backoff
            || delay >= deadline.saturating_duration_since(Instant::now())
        {
            return Err(match retry_after {
                Some(retry_after) => DocError::Throttled { retry_after },
                None => DocError::Unavailable,
            });
        }
        tokio::time::sleep(delay).await;
        Ok(())
    }

    pub(crate) fn backoff(&self, attempt: u8) -> Duration {
        let base = self
            .retry
            .initial_backoff
            .saturating_mul(1_u32 << attempt.min(31))
            .min(self.retry.max_backoff);
        // Fresh randomized hash keys provide per-attempt jitter without
        // adding an RNG dependency.
        let fraction = (RandomState::new().hash_one(attempt) & 1023) as f64 / 1024.0;
        base.mul_f64(0.5 + fraction).min(self.retry.max_backoff)
    }
}

pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<f64>() {
        return Duration::try_from_secs_f64(seconds).ok();
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(SystemTime::now()).unwrap_or_default())
}

pub(crate) fn status_error(status: StatusCode) -> DocError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => DocError::Denied,
        StatusCode::PRECONDITION_FAILED => DocError::VersionChanged,
        StatusCode::PAYLOAD_TOO_LARGE => DocError::TooLarge,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => DocError::UnsupportedMedia,
        status if status.is_redirection() => DocError::OutOfScope,
        _ => DocError::Invalid,
    }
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

pub(crate) async fn json<T: DeserializeOwned>(response: Response, limit: u64) -> Result<T> {
    if response.status() != StatusCode::OK {
        return Err(status_error(response.status()));
    }
    serde_json::from_slice(&bytes(response, limit).await?).map_err(|_| DocError::Invalid)
}

#[derive(Deserialize)]
struct BoxError {
    code: Option<String>,
    context_info: Option<ErrorContext>,
}

#[derive(Deserialize)]
struct ErrorContext {
    errors: Option<Vec<ParameterError>>,
}

#[derive(Deserialize)]
struct ParameterError {
    name: Option<String>,
}

/// Only structured errors for the requested continuation authorize a restart.
pub(crate) async fn rejects_parameter(response: Response, parameter: &str) -> Result<bool> {
    if response.status() != StatusCode::BAD_REQUEST {
        return Err(status_error(response.status()));
    }
    let body = bytes(response, 64 * 1024).await?;
    let Ok(error) = serde_json::from_slice::<BoxError>(&body) else {
        return Ok(false);
    };
    Ok(error.code.as_deref() == Some("invalid_parameter")
        && error
            .context_info
            .and_then(|context| context.errors)
            .is_some_and(|errors| {
                !errors.is_empty()
                    && errors.iter().all(|error| {
                        error
                            .name
                            .as_deref()
                            .is_some_and(|name| name.eq_ignore_ascii_case(parameter))
                    })
            }))
}
