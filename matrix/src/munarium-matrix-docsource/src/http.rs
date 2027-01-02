// SPDX-License-Identifier: Apache-2.0
//! Bounded HTTP reads. Redirects are explicit so a connector can validate a
//! download locator and follow it without forwarding the source credential.

use std::{
    collections::hash_map::RandomState,
    fmt,
    hash::BuildHasher,
    net::IpAddr,
    sync::Arc,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime, Utc};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, RETRY_AFTER},
    Method, Request, RequestBuilder, StatusCode, Url,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::{sync::Mutex, time::Instant};

use crate::{DocError, Result, MAX_RETRY_AFTER};

#[derive(Debug, Clone)]
pub struct EgressPolicy {
    allow_hosts: Vec<String>,
}

impl EgressPolicy {
    pub fn new(allow_hosts: Vec<String>) -> Self {
        Self { allow_hosts }
    }

    pub fn check(&self, url: &Url) -> Result<()> {
        let host = url.host_str().ok_or(DocError::OutOfScope)?;
        let loopback = host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if !url.username().is_empty()
            || url.password().is_some()
            || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !self.allow_hosts.iter().any(|allowed| {
                allowed
                    .trim_matches(['[', ']'])
                    .eq_ignore_ascii_case(host.trim_matches(['[', ']']))
            })
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }
}

/// OAuth access material. Debug and HTTP header debug both redact it.
#[derive(Clone)]
pub struct AccessToken {
    bearer: HeaderValue,
    expires_at: DateTime<Utc>,
}

impl AccessToken {
    pub fn new(value: &str, expires_at: DateTime<Utc>) -> Result<Self> {
        if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(DocError::Invalid);
        }
        let mut bearer: HeaderValue = format!("Bearer {value}")
            .parse()
            .map_err(|_| DocError::Invalid)?;
        bearer.set_sensitive(true);
        Ok(Self { bearer, expires_at })
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken([redacted])")
    }
}

/// Supply a newly obtained access token when called. Use a separate,
/// unauthenticated HttpClient with the asset's egress rules for token HTTP.
#[async_trait]
pub trait TokenProvider: Send + Sync {
    async fn refresh(&self) -> Result<AccessToken>;
}

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_retries: u8,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(10),
        }
    }
}

impl RetryPolicy {
    fn backoff(self, attempt: u8) -> Duration {
        let ceiling = self
            .initial_backoff
            .saturating_mul(1_u32 << attempt.min(31))
            .min(self.max_backoff);
        jitter_backoff(ceiling, RandomState::new().hash_one(attempt))
    }
}

fn jitter_backoff(ceiling: Duration, entropy: u64) -> Duration {
    jitter_within(ceiling / 2, ceiling, entropy)
}

fn jitter_server_delay(delay: Duration, budget: Duration, entropy: u64) -> Duration {
    let window = (delay / 4).min(Duration::from_millis(250));
    jitter_within(delay, budget.min(delay.saturating_add(window)), entropy)
}

fn jitter_within(floor: Duration, ceiling: Duration, entropy: u64) -> Duration {
    floor + (ceiling.saturating_sub(floor) / 1024) * (entropy % 1024) as u32
}

/// A redacted HTTP failure and its status, when there was a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct HttpError {
    pub status: Option<StatusCode>,
    pub reason: DocError,
}

impl From<DocError> for HttpError {
    fn from(reason: DocError) -> Self {
        Self {
            status: None,
            reason: reason.cap_retry_after(),
        }
    }
}

impl From<HttpError> for DocError {
    fn from(error: HttpError) -> Self {
        error.reason
    }
}

struct Auth {
    origin: reqwest::Url,
    provider: Arc<dyn TokenProvider>,
    cached: Mutex<Option<(u64, AccessToken)>>,
}

impl Auth {
    async fn token(&self, rejected: Option<u64>) -> Result<(u64, AccessToken)> {
        let mut slot = self.cached.lock().await;
        let generation = match slot.as_ref() {
            Some((generation, token))
                if Some(*generation) != rejected && token.expires_at > Utc::now() =>
            {
                return Ok((*generation, token.clone()));
            }
            Some((generation, _)) => generation.wrapping_add(1),
            None => 0,
        };
        let token = self.provider.refresh().await?;
        if token.expires_at <= Utc::now() {
            return Err(DocError::Denied);
        }
        *slot = Some((generation, token.clone()));
        Ok((generation, token))
    }
}

#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    egress: EgressPolicy,
    retry: RetryPolicy,
    auth: Option<Arc<Auth>>,
    throttle_delay: Option<Arc<ThrottleDelay>>,
}

type ThrottleDelay = dyn Fn(&HeaderMap) -> Option<Duration> + Send + Sync;

/// A request whose debug output omits URLs, headers and bodies. URLs may
/// contain signed download locators or vendor cursor tokens.
pub struct HttpRequest {
    builder: RequestBuilder,
    read_only: bool,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest").finish_non_exhaustive()
    }
}

impl HttpRequest {
    /// Mark a vendor-documented read endpoint that uses POST, such as a
    /// document listing. Only enable replaying requests with no writes.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    pub fn header(mut self, name: HeaderName, mut value: HeaderValue) -> Self {
        value.set_sensitive(true);
        self.builder = self.builder.header(name, value);
        self
    }

    pub fn query(mut self, query: &impl Serialize) -> Self {
        self.builder = self.builder.query(query);
        self
    }

    pub fn json(mut self, body: &impl Serialize) -> Self {
        self.builder = self.builder.json(body);
        self
    }

    pub fn form(mut self, body: &impl Serialize) -> Self {
        self.builder = self.builder.form(body);
        self
    }
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient").finish_non_exhaustive()
    }
}

impl HttpClient {
    pub fn new(egress: EgressPolicy, retry: RetryPolicy) -> Result<Self> {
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
            auth: None,
            throttle_delay: None,
        })
    }

    /// Supply a vendor delay for a 429 without a usable retry or reset hint.
    /// Explicit delays retain the existing retry count, delay and deadline bounds.
    pub fn with_throttle_delay(
        mut self,
        delay: impl Fn(&HeaderMap) -> Option<Duration> + Send + Sync + 'static,
    ) -> Self {
        self.throttle_delay = Some(Arc::new(delay));
        self
    }

    fn throttle_hint(&self, status: StatusCode, headers: &mut HeaderMap) -> Option<Duration> {
        if let Some(delay) = parse_retry_after(headers) {
            return Some(delay);
        }
        if status != StatusCode::TOO_MANY_REQUESTS {
            return None;
        }
        parse_quota_reset(headers, Utc::now()).or_else(|| {
            let fallback = self.throttle_delay.as_ref()?;
            for (_, value) in headers.iter_mut() {
                value.set_sensitive(true);
            }
            fallback(headers)
        })
    }

    pub fn with_token_provider(
        mut self,
        origin: Url,
        provider: Arc<dyn TokenProvider>,
    ) -> Result<Self> {
        self.egress.check(&origin)?;
        self.auth = Some(Arc::new(Auth {
            origin,
            provider,
            cached: Mutex::new(None),
        }));
        Ok(self)
    }

    pub fn request(&self, method: Method, url: Url) -> HttpRequest {
        let read_only = matches!(method, Method::GET | Method::HEAD);
        HttpRequest {
            builder: self.client.request(method, url),
            read_only,
        }
    }

    /// Read with the cached bearer if configured. The bearer is bound to
    /// the configured origin, including its port. A 401 can refresh once.
    pub async fn send(&self, request: HttpRequest, timeout: Duration) -> Result<HttpResponse> {
        self.send_with_status(request, timeout)
            .await
            .map_err(Into::into)
    }

    /// Like `send`, with the response status preserved on HTTP failures.
    pub async fn send_with_status(
        &self,
        request: HttpRequest,
        timeout: Duration,
    ) -> std::result::Result<HttpResponse, HttpError> {
        self.send_inner(request, timeout, self.auth.as_deref())
            .await
    }

    /// Follow a vendor download locator or call an auth endpoint with no
    /// implicit bearer. Each request still checks egress.
    pub async fn send_without_token(
        &self,
        request: HttpRequest,
        timeout: Duration,
    ) -> Result<HttpResponse> {
        self.send_without_token_with_status(request, timeout)
            .await
            .map_err(Into::into)
    }

    /// Like `send_without_token`, with the response status preserved on failure.
    pub async fn send_without_token_with_status(
        &self,
        request: HttpRequest,
        timeout: Duration,
    ) -> std::result::Result<HttpResponse, HttpError> {
        self.send_inner(request, timeout, None).await
    }

    async fn send_inner(
        &self,
        request: HttpRequest,
        timeout: Duration,
        auth: Option<&Auth>,
    ) -> std::result::Result<HttpResponse, HttpError> {
        let HttpRequest { builder, read_only } = request;
        let mut request = builder.build().map_err(|_| DocError::Invalid)?;
        self.egress.check(request.url())?;
        if auth.is_some_and(|a| a.origin.origin() != request.url().origin()) {
            return Err(DocError::OutOfScope.into());
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(DocError::Invalid)?;
        if let Some(value) = request.headers_mut().get_mut(AUTHORIZATION) {
            value.set_sensitive(true);
        }
        tokio::time::timeout_at(deadline, self.attempt(&request, deadline, auth, read_only))
            .await
            .map_err(|_| HttpError::from(DocError::Unavailable))?
    }

    async fn attempt(
        &self,
        request: &Request,
        deadline: Instant,
        auth: Option<&Auth>,
        read_only: bool,
    ) -> std::result::Result<HttpResponse, HttpError> {
        let mut token = match auth {
            Some(auth) => Some(auth.token(None).await?),
            None => None,
        };
        let mut refreshed = false;
        let mut retries = 0;
        let retry_budget = self.retry.max_backoff.min(MAX_RETRY_AFTER);
        loop {
            if let (Some(auth), Some((_, cached))) = (auth, &token) {
                if cached.expires_at <= Utc::now() {
                    token = Some(auth.token(None).await?);
                }
            }
            let mut request = request.try_clone().ok_or(DocError::Invalid)?;
            if let Some((_, token)) = &token {
                request
                    .headers_mut()
                    .insert(AUTHORIZATION, token.bearer.clone());
            }
            *request.timeout_mut() = Some(deadline.saturating_duration_since(Instant::now()));
            let backoff = self.retry.backoff(retries);
            let (error, delay) = match self.client.execute(request).await {
                Ok(mut response) => {
                    let status = response.status();
                    let failure = |reason| HttpError {
                        status: Some(status),
                        ..HttpError::from(reason)
                    };
                    match status {
                        status if status.is_success() || status.is_redirection() => {
                            // A signed Location or vendor-specific cursor header
                            // remains available to callers but redacted in Debug.
                            for (_, value) in response.headers_mut() {
                                value.set_sensitive(true);
                            }
                            return Ok(HttpResponse(response));
                        }
                        StatusCode::UNAUTHORIZED => match (auth, &token, refreshed) {
                            (Some(auth), Some((generation, _)), false) => {
                                token = Some(auth.token(Some(*generation)).await?);
                                refreshed = true;
                                continue;
                            }
                            _ => return Err(failure(DocError::Denied)),
                        },
                        StatusCode::FORBIDDEN => return Err(failure(DocError::Denied)),
                        StatusCode::PRECONDITION_FAILED => {
                            return Err(failure(DocError::VersionChanged))
                        }
                        StatusCode::PAYLOAD_TOO_LARGE => return Err(failure(DocError::TooLarge)),
                        StatusCode::UNSUPPORTED_MEDIA_TYPE => {
                            return Err(failure(DocError::UnsupportedMedia))
                        }
                        status @ (StatusCode::TOO_MANY_REQUESTS
                        | StatusCode::SERVICE_UNAVAILABLE) => {
                            let hint = self.throttle_hint(status, response.headers_mut());
                            let retry_after = hint.unwrap_or(backoff);
                            let wait = hint.map_or(backoff, |hint| {
                                let budget = retry_budget
                                    .min(deadline.saturating_duration_since(Instant::now()));
                                jitter_server_delay(
                                    hint,
                                    budget,
                                    RandomState::new().hash_one(retries),
                                )
                            });
                            let error = if status == StatusCode::TOO_MANY_REQUESTS || hint.is_some()
                            {
                                crate::record_http_status(read_only, status.as_u16());
                                DocError::Throttled { retry_after }
                            } else {
                                DocError::Unavailable
                            };
                            (failure(error), wait)
                        }
                        status if status.is_server_error() => {
                            (failure(DocError::Unavailable), backoff)
                        }
                        _ => return Err(failure(DocError::Invalid)),
                    }
                }
                Err(_) => (HttpError::from(DocError::Unavailable), backoff),
            };
            if !read_only
                || retries == self.retry.max_retries
                || delay > retry_budget
                || delay >= deadline.saturating_duration_since(Instant::now())
            {
                return Err(error);
            }
            tokio::time::sleep(delay).await;
            retries += 1;
        }
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(SystemTime::now()).unwrap_or_default())
}

fn parse_quota_reset(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let legacy = headers
        .get_all("x-ratelimit-reset")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| parse_reset_at(value.trim(), now));
    let structured = headers
        .get_all("ratelimit")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(parse_ratelimit_delay);
    legacy.chain(structured).max()
}

fn parse_reset_at(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let delay = if let Ok(epoch) = value.parse::<u64>() {
        let seconds = epoch.checked_sub(u64::try_from(now.timestamp()).ok()?)?;
        Duration::from_secs(seconds)
            .checked_sub(Duration::from_nanos(now.timestamp_subsec_nanos().into()))?
    } else {
        let reset = value.parse::<DateTime<Utc>>().ok().or_else(|| {
            NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%MZ")
                .ok()
                .map(|at| at.and_utc())
        })?;
        (reset - now).to_std().ok()?
    };
    (!delay.is_zero()).then_some(delay)
}

fn parse_ratelimit_delay(value: &str) -> Option<Duration> {
    // Split policy entries and parameters outside quoted strings only.
    let mut quoted = false;
    let mut escaped = false;
    value
        .split(|ch| {
            if escaped {
                escaped = false;
                return false;
            }
            match ch {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                ',' | ';' if !quoted => return true,
                _ => {}
            }
            false
        })
        .filter_map(|parameter| {
            let (key, seconds) = parameter.split_once('=')?;
            if key.trim() == "t" {
                let seconds = seconds.trim().parse().ok()?;
                Some(Duration::from_secs(seconds))
            } else {
                None
            }
        })
        .max()
}

pub struct HttpResponse(reqwest::Response);

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl HttpResponse {
    pub fn status(&self) -> StatusCode {
        self.0.status()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.0.headers()
    }

    pub async fn bytes(mut self, max_bytes: u64) -> Result<Vec<u8>> {
        if self.0.content_length().is_some_and(|size| size > max_bytes) {
            return Err(DocError::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = self.0.chunk().await.map_err(|_| DocError::Unavailable)? {
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
                return Err(DocError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub async fn json<T: DeserializeOwned>(self, max_bytes: u64) -> Result<T> {
        serde_json::from_slice(&self.bytes(max_bytes).await?).map_err(|_| DocError::Invalid)
    }
}

/// Resolve a vendor-supplied next URL on the same API origin. Send it with
/// HttpClient to apply the configured egress check as well.
pub fn next_url(current: &Url, link: &str) -> Result<Url> {
    let next = current.join(link).map_err(|_| DocError::Invalid)?;
    if next.origin() != current.origin() {
        return Err(DocError::OutOfScope);
    }
    if &next == current {
        return Err(DocError::Invalid);
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{FakeHttp, ScriptedResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TIMEOUT: Duration = Duration::from_secs(10);
    const MARKER: &str = "fictional-redaction-marker";

    fn client() -> HttpClient {
        HttpClient::new(
            EgressPolicy::new(vec!["127.0.0.1".into()]),
            RetryPolicy::default(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn keeps_client_status_without_changing_legacy_error_classes() {
        let fake = FakeHttp::start([
            ScriptedResponse::new(StatusCode::NOT_FOUND, MARKER),
            ScriptedResponse::new(StatusCode::GONE, MARKER),
            ScriptedResponse::new(StatusCode::NOT_FOUND, MARKER),
        ])
        .await;
        let client = client();
        let url = fake.base_url.join(&format!("?cursor={MARKER}")).unwrap();
        let missing = client
            .send_with_status(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        let gone = client
            .send_without_token_with_status(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(missing.status, Some(StatusCode::NOT_FOUND));
        assert_eq!(gone.status, Some(StatusCode::GONE));
        assert_eq!(missing.reason, DocError::Invalid);
        assert_eq!(gone.reason, DocError::Invalid);
        assert!(!format!("{missing:?} {missing} {gone:?} {gone}").contains(MARKER));
        assert_eq!(
            client
                .send(client.request(Method::GET, url), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::Invalid
        );
        assert_eq!(fake.requests().len(), 3);
    }

    #[tokio::test]
    async fn honors_connector_fallback_and_gives_retry_after_precedence() {
        const QUOTA: &str = "x-fictional-quota-delay-ms";
        let mut first = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        first.headers.insert(QUOTA, HeaderValue::from_static("40"));
        let mut last = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        last.headers.insert(QUOTA, HeaderValue::from_static("1"));
        last.headers
            .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        last.headers
            .insert("ratelimit", HeaderValue::from_static(r#""quota";r=0;t=42"#));
        let fake = FakeHttp::start([first, ScriptedResponse::new(StatusCode::OK, ""), last]).await;
        let invoked = Arc::new(AtomicUsize::new(0));
        let calls = invoked.clone();
        let client = client().with_throttle_delay(move |headers| {
            calls.fetch_add(1, Ordering::SeqCst);
            let delay = headers.get(QUOTA)?;
            assert!(delay.is_sensitive());
            Some(Duration::from_millis(delay.to_str().ok()?.parse().ok()?))
        });
        client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap();
        let exhausted = client
            .send_with_status(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(exhausted.status, Some(StatusCode::TOO_MANY_REQUESTS));
        assert_eq!(
            exhausted.reason,
            DocError::Throttled {
                retry_after: Duration::from_secs(60)
            }
        );
        assert_eq!(invoked.load(Ordering::SeqCst), 1);
        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[1].received_at - requests[0].received_at >= Duration::from_millis(40));
    }

    #[test]
    fn parses_absolute_and_structured_quota_resets() {
        let now: DateTime<Utc> = "2026-12-04T12:00:00Z".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-reset", "2026-12-04T12:00:10Z".parse().unwrap());
        assert_eq!(
            parse_quota_reset(&headers, now),
            Some(Duration::from_secs(10))
        );
        headers.insert("x-ratelimit-reset", "2026-12-04T12:02Z".parse().unwrap());
        assert_eq!(
            parse_quota_reset(&headers, now),
            Some(Duration::from_secs(120))
        );
        headers.insert(
            "x-ratelimit-reset",
            (now.timestamp() + 20).to_string().parse().unwrap(),
        );
        assert_eq!(
            parse_quota_reset(&headers, now),
            Some(Duration::from_secs(20))
        );

        headers.append(
            "ratelimit",
            r#""policy;t=999;quoted";r=0;t=7, "policy2";r=0;t=30"#
                .parse()
                .unwrap(),
        );
        headers.append("ratelimit", r#""policy3";t=45"#.parse().unwrap());
        assert_eq!(
            parse_quota_reset(&headers, now),
            Some(Duration::from_secs(45))
        );
        headers.remove("ratelimit");
        headers.insert("x-ratelimit-reset", "2026-12-04T11:59:59Z".parse().unwrap());
        headers.insert("ratelimit", r#""policy";t=invalid"#.parse().unwrap());
        assert_eq!(parse_quota_reset(&headers, now), None);
    }

    #[tokio::test]
    async fn uses_shared_quota_hints_and_caps_every_reported_throttle_delay() {
        let mut reset = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        reset
            .headers
            .insert("ratelimit", HeaderValue::from_static(r#""quota";r=0;t=1"#));
        let mut distant = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        distant.headers.insert(
            "x-ratelimit-reset",
            HeaderValue::from_static("2090-01-01T00:00:00Z"),
        );
        let mut unavailable = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, MARKER);
        unavailable
            .headers
            .insert(RETRY_AFTER, HeaderValue::from_static("3600"));
        let fake = FakeHttp::start([
            reset,
            ScriptedResponse::new(StatusCode::OK, ""),
            distant,
            unavailable,
            ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER),
        ])
        .await;
        let client = client().with_throttle_delay(|_| Some(Duration::MAX));
        let url = fake.base_url.clone();
        client
            .send(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap();
        let calls = fake.requests();
        assert!(calls[1].received_at - calls[0].received_at >= Duration::from_secs(1));
        let expected = DocError::Throttled {
            retry_after: MAX_RETRY_AFTER,
        };
        assert_eq!(
            client
                .send(client.request(Method::GET, url.clone()), TIMEOUT)
                .await
                .unwrap_err(),
            expected
        );
        let error = client
            .send_with_status(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            HttpError {
                status: Some(StatusCode::SERVICE_UNAVAILABLE),
                reason: expected
            }
        );
        assert_eq!(
            client
                .send_without_token(client.request(Method::GET, url), TIMEOUT)
                .await
                .unwrap_err(),
            expected
        );
        assert_eq!(fake.requests().len(), 5);
    }

    #[test]
    fn retry_jitter_varies_within_the_capped_window() {
        let ceiling = Duration::from_secs(4);
        assert_eq!(jitter_backoff(ceiling, 0), Duration::from_secs(2));
        let spread = jitter_backoff(ceiling, 1023);
        assert!(Duration::from_secs(3) < spread && spread <= ceiling);
        let policy = RetryPolicy {
            max_backoff: ceiling,
            ..RetryPolicy::default()
        };
        let delay = policy.backoff(31);
        assert!((ceiling / 2..=ceiling).contains(&delay));

        let advertised = Duration::from_secs(1);
        let budget = Duration::from_millis(1150);
        assert_eq!(jitter_server_delay(advertised, budget, 0), advertised);
        let delayed = jitter_server_delay(advertised, budget, 1023);
        assert!(advertised < delayed && delayed <= budget);
        assert_eq!(jitter_server_delay(ceiling, budget, 1023), ceiling);
    }

    #[tokio::test]
    async fn honors_retry_after_and_preserves_delays_over_the_budget() {
        let mut first = ScriptedResponse::new(StatusCode::TOO_MANY_REQUESTS, MARKER);
        first
            .headers
            .insert(RETRY_AFTER, HeaderValue::from_static("1"));
        let mut last = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, MARKER);
        last.headers
            .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        let fake =
            FakeHttp::start([first, ScriptedResponse::json(serde_json::json!({})), last]).await;
        let client = client();
        assert!(client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap()
            .status()
            .is_success());
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].received_at - requests[0].received_at >= Duration::from_secs(1));
        assert_eq!(
            client
                .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::Throttled {
                retry_after: Duration::from_secs(60)
            }
        );
        assert_eq!(fake.requests().len(), 3);
    }

    struct Provider(AtomicUsize);

    struct ThrottledProvider;

    #[async_trait]
    impl TokenProvider for ThrottledProvider {
        async fn refresh(&self) -> Result<AccessToken> {
            Err(DocError::Throttled {
                retry_after: Duration::MAX,
            })
        }
    }

    #[tokio::test]
    async fn caps_throttle_errors_from_custom_token_providers() {
        let fake = FakeHttp::start([]).await;
        let client = client()
            .with_token_provider(fake.base_url.clone(), Arc::new(ThrottledProvider))
            .unwrap();
        let error = client
            .send_with_status(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            HttpError {
                status: None,
                reason: DocError::Throttled {
                    retry_after: MAX_RETRY_AFTER
                }
            }
        );
        assert!(fake.requests().is_empty());
    }

    #[tokio::test]
    async fn token_refresh_error_has_no_resource_http_status() {
        let fake = FakeHttp::start([ScriptedResponse::new(StatusCode::UNAUTHORIZED, MARKER)]).await;
        let client = client()
            .with_token_provider(fake.base_url.clone(), Arc::new(ThrottledProvider))
            .unwrap();
        let auth = client.auth.as_ref().unwrap();
        let expiry = Utc::now() + chrono::TimeDelta::hours(1);
        *auth.cached.lock().await = Some((0, AccessToken::new(MARKER, expiry).unwrap()));
        let error = client
            .send_with_status(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error.status, None);
        assert_eq!(
            error.reason,
            DocError::Throttled {
                retry_after: MAX_RETRY_AFTER
            }
        );
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test]
    async fn malformed_retry_after_leaves_503_unavailable() {
        let mut response = ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, MARKER);
        response
            .headers
            .insert(RETRY_AFTER, HeaderValue::from_static("invalid"));
        let fake = FakeHttp::start([response]).await;
        let client = HttpClient::new(
            EgressPolicy::new(vec!["127.0.0.1".into()]),
            RetryPolicy {
                max_retries: 0,
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let error = client
            .send_with_status(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error.status, Some(StatusCode::SERVICE_UNAVAILABLE));
        assert_eq!(error.reason, DocError::Unavailable);
    }

    #[async_trait]
    impl TokenProvider for Provider {
        async fn refresh(&self) -> Result<AccessToken> {
            let next = self.0.fetch_add(1, Ordering::SeqCst);
            AccessToken::new(
                &format!("{MARKER}-{next}"),
                Utc::now() + chrono::TimeDelta::hours(1),
            )
        }
    }

    #[tokio::test]
    async fn expiry_and_one_401_refresh_leave_the_second_401_denied() {
        let fake = FakeHttp::start([
            ScriptedResponse::new(StatusCode::OK, ""),
            ScriptedResponse::new(StatusCode::UNAUTHORIZED, MARKER),
            ScriptedResponse::new(StatusCode::UNAUTHORIZED, MARKER),
        ])
        .await;
        let provider = Arc::new(Provider(AtomicUsize::new(0)));
        let client = client()
            .with_token_provider(fake.base_url.clone(), provider.clone())
            .unwrap();
        let auth = client.auth.as_ref().unwrap();
        *auth.cached.lock().await = Some((0, AccessToken::new(MARKER, Utc::now()).unwrap()));
        let url = fake.base_url.join(&format!("?cursor={MARKER}")).unwrap();
        client
            .send(client.request(Method::GET, url.clone()), TIMEOUT)
            .await
            .unwrap();
        let error = client
            .send(client.request(Method::GET, url), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error, DocError::Denied);
        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(provider.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            requests[0].headers[AUTHORIZATION],
            format!("Bearer {MARKER}-0")
        );
        assert_eq!(
            requests[1].headers[AUTHORIZATION],
            requests[0].headers[AUTHORIZATION]
        );
        assert_eq!(
            requests[2].headers[AUTHORIZATION],
            format!("Bearer {MARKER}-1")
        );
        let token = &auth.cached.lock().await.as_ref().unwrap().1.clone();
        assert!(!format!("{client:?} {token:?} {requests:?} {error:?} {error}").contains(MARKER));
    }

    #[tokio::test]
    async fn rejects_unlisted_hosts_and_does_not_forward_a_redirect() {
        let mut redirect = ScriptedResponse::new(StatusCode::FOUND, "");
        redirect.headers.insert(
            "location",
            HeaderValue::from_static("https://example.com/secret"),
        );
        let fake = FakeHttp::start([redirect]).await;
        let client = client();
        let response = client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        let next = response.headers()["location"].to_str().unwrap();
        assert_eq!(next_url(&fake.base_url, next), Err(DocError::OutOfScope));
        assert_eq!(
            client
                .send_without_token(client.request(Method::GET, next.parse().unwrap()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::OutOfScope
        );
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test]
    async fn enforces_stream_limit_and_surfaces_precondition_failure() {
        use axum::body::{Body, Bytes};
        let chunks = tokio_stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"ov")),
            Ok(Bytes::from_static(b"er")),
        ]);
        let fake = FakeHttp::start([
            ScriptedResponse::new(StatusCode::OK, Body::from_stream(chunks)),
            ScriptedResponse::new(StatusCode::PRECONDITION_FAILED, MARKER),
        ])
        .await;
        let client = client();
        let response = client
            .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
            .await
            .unwrap();
        assert!(!response.headers().contains_key("content-length"));
        assert_eq!(response.bytes(3).await, Err(DocError::TooLarge));
        assert_eq!(
            client
                .send(client.request(Method::GET, fake.base_url.clone()), TIMEOUT)
                .await
                .unwrap_err(),
            DocError::VersionChanged
        );
        assert_eq!(fake.requests().len(), 2);
    }

    #[test]
    fn reads_retry_after_http_dates() {
        let mut headers = HeaderMap::new();
        let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(10));
        headers.insert(RETRY_AFTER, date.parse().unwrap());
        let delay = parse_retry_after(&headers).unwrap();
        assert!(delay > Duration::from_secs(8) && delay <= Duration::from_secs(10));
    }
}
