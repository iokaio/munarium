// SPDX-License-Identifier: Apache-2.0

use std::{
    fmt,
    future::Future,
    net::IpAddr,
    time::{Duration, SystemTime},
};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    http::{EgressPolicy, RetryPolicy},
    DocError, Result,
};
use reqwest::{
    header::{HeaderValue, RETRY_AFTER},
    Client, RequestBuilder, Response, StatusCode, Url,
};
use serde::de::DeserializeOwned;
use tokio::{sync::Mutex, time::Instant};

use crate::auth::Credentials;

const METADATA_LIMIT: u64 = 16 * 1024 * 1024;
const IMDS_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
const IMDS_MIN_BACKOFF: Duration = Duration::from_secs(1);
pub(crate) const USER_AGENT: &str = concat!("NONISV|Munarium|Matrix/", env!("CARGO_PKG_VERSION"));

pub(crate) struct Token {
    pub(crate) bearer: HeaderValue,
    pub(crate) expires: Instant,
}

impl Token {
    pub(crate) fn new(value: &str, lifetime: u64) -> Result<Self> {
        if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_whitespace()) || lifetime == 0
        {
            return Err(DocError::Denied);
        }
        let mut bearer: HeaderValue = format!("Bearer {value}")
            .parse()
            .map_err(|_| DocError::Denied)?;
        bearer.set_sensitive(true);
        let expires = Instant::now()
            .checked_add(Duration::from_secs(lifetime - (lifetime / 10).min(60)))
            .ok_or(DocError::Invalid)?;
        Ok(Self { bearer, expires })
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token([redacted])")
    }
}

pub(crate) struct Http {
    client: Client,
    graph: Url,
    egress: EgressPolicy,
    allow_hosts: Vec<String>,
    retry: RetryPolicy,
    credentials: Credentials,
    token: Mutex<Option<Token>>,
}

impl Http {
    pub(crate) fn new(
        graph: Url,
        hosts: Vec<String>,
        credentials: Credentials,
        retry: RetryPolicy,
    ) -> Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .retry(reqwest::retry::never())
            .no_proxy()
            .user_agent(USER_AGENT)
            .build()
            .map_err(|_| DocError::Invalid)?;
        Ok(Self {
            client,
            graph,
            egress: EgressPolicy::new(hosts.clone()),
            allow_hosts: hosts,
            retry,
            credentials,
            token: Mutex::new(None),
        })
    }

    pub(crate) fn graph(&self) -> &Url {
        &self.graph
    }

    pub(crate) fn check_graph(&self, url: &Url) -> Result<()> {
        self.check(url)?;
        if url.origin() != self.graph.origin() {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }

    fn check(&self, url: &Url) -> Result<()> {
        if url.fragment().is_some() {
            return Err(DocError::OutOfScope);
        }
        self.egress.check(url)
    }

    pub(crate) async fn get(&self, url: Url, deadline: Instant) -> Result<Response> {
        self.check_graph(&url)?;
        let bearer = self.bearer(None, deadline).await?;
        let mut response = self
            .send(
                self.client
                    .get(url.clone())
                    .header("authorization", bearer.clone()),
                deadline,
            )
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let bearer = self.bearer(Some(&bearer), deadline).await?;
            response = self
                .send(
                    self.client.get(url).header("authorization", bearer),
                    deadline,
                )
                .await?;
        }
        Ok(response)
    }

    async fn bearer(
        &self,
        rejected: Option<&HeaderValue>,
        deadline: Instant,
    ) -> Result<HeaderValue> {
        let mut cached = self.token.lock().await;
        if let Some(token) = cached.as_ref() {
            if Instant::now() < token.expires && rejected != Some(&token.bearer) {
                return Ok(token.bearer.clone());
            }
        }
        let token = self.credentials.refresh(self, deadline).await?;
        let bearer = token.bearer.clone();
        *cached = Some(token);
        Ok(bearer)
    }

    pub(crate) async fn download(&self, url: Url, deadline: Instant) -> Result<Response> {
        self.check(&url)?;
        self.send(self.client.get(url), deadline).await
    }

    pub(crate) async fn oauth(
        &self,
        url: Url,
        form: &[(&str, &str)],
        deadline: Instant,
    ) -> Result<Response> {
        self.check(&url)?;
        self.send_with_retry(
            self.client.post(url).form(form),
            deadline,
            false,
            false,
            |response| async { Ok(response) },
        )
        .await
    }

    pub(crate) async fn imds<T, F, Fut>(&self, url: Url, deadline: Instant, finish: F) -> Result<T>
    where
        F: Fn(Response) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        // VM IMDS uses a fixed link-local endpoint.
        let mut endpoint = url.clone();
        endpoint.set_query(None);
        if endpoint.as_str() == crate::auth::IMDS_ENDPOINT {
            if !self.host_is_allowed("169.254.169.254") {
                return Err(DocError::OutOfScope);
            }
        } else {
            self.check(&url)?;
        }
        let request = self.client.get(url).header("metadata", "true");
        self.send_with_retry(request, deadline, true, false, finish)
            .await
    }

    pub(crate) async fn hosted_identity(
        &self,
        url: Url,
        header: HeaderValue,
        deadline: Instant,
    ) -> Result<Response> {
        let host = url.host_str().ok_or(DocError::OutOfScope)?;
        // Azure injects the local endpoint. Its cleartext exception is for
        // this credential exchange alone and still requires allowHosts.
        if !matches!(url.scheme(), "http" | "https")
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !is_local_identity_host(host)
            || !self.host_is_allowed(host)
        {
            return Err(DocError::OutOfScope);
        }
        let request = self.client.get(url).header("x-identity-header", header);
        self.send_with_retry(request, deadline, false, false, |response| async {
            Ok(response)
        })
        .await
    }

    fn host_is_allowed(&self, host: &str) -> bool {
        self.allow_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }

    // Keep Graph's 410, 404 and Location visible to the endpoint-specific caller.
    async fn send(&self, request: RequestBuilder, deadline: Instant) -> Result<Response> {
        self.send_with_retry(request, deadline, false, true, |response| async {
            Ok(response)
        })
        .await
    }

    async fn send_with_retry<T, F, Fut>(
        &self,
        request: RequestBuilder,
        deadline: Instant,
        imds: bool,
        source: bool,
        finish: F,
    ) -> Result<T>
    where
        F: Fn(Response) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let initial = if imds {
            self.retry.initial_backoff.max(IMDS_MIN_BACKOFF)
        } else {
            self.retry.initial_backoff
        };
        let max_backoff = self.retry.max_backoff;
        for attempt in 0..=self.retry.max_retries {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DocError::Unavailable);
            }
            let backoff = initial
                .saturating_mul(1 << attempt.min(31))
                .min(max_backoff);
            // A single local IMDS attempt must leave time to retry a timeout.
            let attempt_timeout = if imds {
                remaining.min(IMDS_ATTEMPT_TIMEOUT)
            } else {
                remaining
            };
            let (delay, error) = match request
                .try_clone()
                .ok_or(DocError::Invalid)?
                .timeout(attempt_timeout)
                .send()
                .await
            {
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                    ) || response.status().as_u16() == 509 =>
                {
                    let retry_after = response.headers().get(RETRY_AFTER);
                    let server_delay = retry_after
                        .and_then(|header| header.to_str().ok())
                        .and_then(parse_retry_after);
                    let delay = if imds {
                        server_delay.unwrap_or_default().max(backoff)
                    } else {
                        server_delay.unwrap_or(backoff)
                    };
                    let error = if response.status() == StatusCode::TOO_MANY_REQUESTS
                        || server_delay.is_some()
                        || response.status().as_u16() == 509 && retry_after.is_some()
                    {
                        munarium_matrix_docsource::record_http_status(
                            source,
                            response.status().as_u16(),
                        );
                        DocError::Throttled { retry_after: delay }
                    } else {
                        DocError::Unavailable
                    };
                    (delay, error)
                }
                Ok(response) if response.status().is_server_error() => {
                    (backoff, DocError::Unavailable)
                }
                Ok(response)
                    if imds
                        && matches!(
                            response.status(),
                            StatusCode::NOT_FOUND | StatusCode::GONE
                        ) =>
                {
                    (backoff, DocError::Unavailable)
                }
                Ok(response) => match finish(response).await {
                    Err(DocError::Unavailable) if imds => (backoff, DocError::Unavailable),
                    result => return result,
                },
                Err(error) if error.is_timeout() && !imds => return Err(DocError::Unavailable),
                Err(_) => (backoff, DocError::Unavailable),
            };
            if attempt == self.retry.max_retries
                || delay > max_backoff
                || delay >= deadline.saturating_duration_since(Instant::now())
            {
                return Err(error);
            }
            tokio::time::sleep(delay).await;
        }
        Err(DocError::Unavailable)
    }
}

fn is_local_identity_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_link_local() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local()
        }
        Err(_) => false,
    }
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse() {
        return Some(Duration::from_secs(seconds));
    }
    let date: DateTime<Utc> = httpdate::parse_http_date(value).ok()?.into();
    let now: DateTime<Utc> = SystemTime::now().into();
    Some((date - now).to_std().unwrap_or_default())
}

pub(crate) fn expect_ok(response: &Response) -> Result<()> {
    match response.status() {
        StatusCode::OK => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(DocError::Denied),
        StatusCode::PRECONDITION_FAILED => Err(DocError::VersionChanged),
        StatusCode::PAYLOAD_TOO_LARGE => Err(DocError::TooLarge),
        _ => Err(DocError::Invalid),
    }
}

pub(crate) async fn json<T: DeserializeOwned>(response: Response) -> Result<T> {
    expect_ok(&response)?;
    serde_json::from_slice(&bytes(response, METADATA_LIMIT).await?).map_err(|_| DocError::Invalid)
}

pub(crate) async fn bytes(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|size| size > limit) {
        return Err(DocError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DocError::Unavailable)? {
        if (body.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(DocError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
