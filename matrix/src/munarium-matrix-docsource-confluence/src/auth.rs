// SPDX-License-Identifier: Apache-2.0
use std::{fmt, future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use munarium_matrix_docsource::{
    http::{AccessToken, HttpClient, HttpError, TokenProvider},
    DocError, Result,
};
use reqwest::{
    header::{HeaderValue, ACCEPT, AUTHORIZATION},
    Method, StatusCode, Url,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(30);
pub const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ACCESS_LIFETIME: i64 = 24 * 60 * 60;
pub const MAX_REFRESH_TOKEN_BYTES: usize = 16 * 1024;
pub(crate) const SCOPES: &[&str] = &[
    "read:space:confluence",
    "read:page:confluence",
    "read:attachment:confluence",
    "read:content-details:confluence",
    "read:content.metadata:confluence",
];

fn read_only(scope: &str) -> bool {
    scope == "offline_access"
        || ["read:", "readonly:", "search:"].iter().any(|prefix| {
            scope
                .strip_prefix(prefix)
                .is_some_and(|name| !name.is_empty())
        })
}

fn granted_scopes(scope: &str) -> Result<Vec<&str>> {
    let granted: Vec<_> = scope.split_ascii_whitespace().collect();
    if !SCOPES.iter().all(|scope| granted.contains(scope))
        || !granted.iter().all(|scope| read_only(scope))
    {
        return Err(DocError::Denied);
    }
    Ok(granted)
}

/// A credential supplied by the operator via environment or a mounted file.
#[derive(Clone)]
pub enum SecretRef {
    Env(String),
    File(PathBuf),
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretRef([redacted])")
    }
}

impl SecretRef {
    pub fn resolve(&self) -> Result<Zeroizing<String>> {
        let mut value = Zeroizing::new(match self {
            Self::Env(name) => std::env::var(name).map_err(|_| DocError::Denied)?,
            Self::File(path) => std::fs::read_to_string(path).map_err(|_| DocError::Denied)?,
        });
        let length = value.trim_end_matches(['\r', '\n']).len();
        value.truncate(length);
        check_refresh_token(&value)?;
        Ok(value)
    }
}

pub fn check_refresh_token(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > MAX_REFRESH_TOKEN_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(DocError::Denied);
    }
    Ok(())
}

/// An access token and the response metadata needed for independent scope checks.
#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthAccess {
    pub token: Zeroizing<String>,
    pub scope: String,
    pub expires_at: DateTime<Utc>,
}

impl OAuthAccess {
    pub fn reusable(&self) -> bool {
        self.expires_at > Utc::now()
    }
}

pub struct OAuthSession {
    pub generation: i64,
    pub access: OAuthAccess,
    pub reused: bool,
}

pub struct OAuthRotation {
    pub refresh_token: Zeroizing<String>,
    /// A successful exchange can rotate the refresh token even if its access
    /// token is unusable. Persist the rotation in either case.
    pub access: Option<OAuthAccess>,
}

pub type RefreshExchange = Box<
    dyn FnOnce(Zeroizing<String>) -> Pin<Box<dyn Future<Output = Result<OAuthRotation>> + Send>>
        + Send,
>;

/// Serialize exchanges for one grant, including across replicas. A reusable
/// committed access token may satisfy the request without another exchange.
#[async_trait]
pub trait OAuthRefreshStore: Send + Sync {
    async fn refresh(
        &self,
        rejected_generation: Option<i64>,
        exchange: RefreshExchange,
    ) -> Result<OAuthSession>;
}

/// Verify a session, allowing one recovery when the vendor rejects a cached
/// generation. Preserve the HTTP status so a 403 or a scope denial cannot
/// authorize another exchange.
pub async fn verify_oauth_session<T, Verification>(
    store: &dyn OAuthRefreshStore,
    rejected_generation: Option<i64>,
    exchange: impl Fn() -> RefreshExchange,
    verify: impl Fn(OAuthAccess) -> Verification,
) -> Result<(i64, T)>
where
    Verification: Future<Output = std::result::Result<T, HttpError>>,
{
    let session = store.refresh(rejected_generation, exchange()).await?;
    match verify(session.access).await {
        Ok(access) => Ok((session.generation, access)),
        Err(error) if session.reused && error.status == Some(StatusCode::UNAUTHORIZED) => {
            let next = store.refresh(Some(session.generation), exchange()).await?;
            Ok((next.generation, verify(next.access).await?))
        }
        Err(error) => Err(error.into()),
    }
}

pub enum Authentication {
    ApiToken {
        email: SecretRef,
        token: SecretRef,
    },
    OAuth {
        client_id: String,
        client_secret: SecretRef,
        refresh_tokens: Arc<dyn OAuthRefreshStore>,
    },
}

impl fmt::Debug for Authentication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Authentication([redacted])")
    }
}

pub(crate) fn basic(email: &SecretRef, token: &SecretRef) -> Result<HeaderValue> {
    let email = email.resolve()?;
    if email.contains(':') {
        return Err(DocError::Denied);
    }
    let token = token.resolve()?;
    let credentials = Zeroizing::new(format!("{}:{}", email.as_str(), token.as_str()));
    let encoded = Zeroizing::new(STANDARD.encode(credentials.as_bytes()));
    let value = Zeroizing::new(format!("Basic {}", encoded.as_str()));
    let mut header = HeaderValue::from_str(&value).map_err(|_| DocError::Denied)?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) struct OAuth {
    pub(crate) http: HttpClient,
    pub(crate) endpoint: Url,
    pub(crate) resources_endpoint: Url,
    pub(crate) cloud_id: uuid::Uuid,
    pub(crate) client_id: String,
    pub(crate) client_secret: SecretRef,
    pub(crate) refresh_tokens: Arc<dyn OAuthRefreshStore>,
    pub(crate) verified_scopes: Mutex<Vec<String>>,
    pub(crate) last_generation: Mutex<Option<i64>>,
}

#[derive(Serialize)]
struct RefreshRequest<'a> {
    grant_type: &'static str,
    client_id: &'a str,
    client_secret: &'a str,
    refresh_token: &'a str,
}

#[derive(Deserialize)]
struct RefreshResponse {
    refresh_token: Zeroizing<String>,
    access_token: Option<Zeroizing<String>>,
    expires_in: Option<i64>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct Resource {
    id: uuid::Uuid,
    scopes: Vec<String>,
}

#[async_trait]
impl TokenProvider for OAuth {
    async fn refresh(&self) -> Result<AccessToken> {
        let mut last_generation = self.last_generation.lock().await;
        let (generation, access) = verify_oauth_session(
            self.refresh_tokens.as_ref(),
            *last_generation,
            || {
                let http = self.http.clone();
                let endpoint = self.endpoint.clone();
                let client_id = self.client_id.clone();
                let client_secret = self.client_secret.clone();
                Box::new(move |token| {
                    Box::pin(exchange(http, endpoint, client_id, client_secret, token))
                })
            },
            |response| self.verify_access(response),
        )
        .await?;
        *last_generation = Some(generation);
        Ok(access)
    }
}

impl OAuth {
    async fn verify_access(
        &self,
        response: OAuthAccess,
    ) -> std::result::Result<AccessToken, HttpError> {
        let granted = granted_scopes(&response.scope)?;
        let access = AccessToken::new(&response.token, response.expires_at)?;
        let value = Zeroizing::new(format!("Bearer {}", response.token.as_str()));
        let bearer = HeaderValue::from_str(&value).map_err(|_| DocError::Denied)?;
        let request = self
            .http
            .request(Method::GET, self.resources_endpoint.clone())
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(AUTHORIZATION, bearer);
        let resources = self
            .http
            .send_without_token_with_status(request, TIMEOUT)
            .await?;
        if resources.status() != StatusCode::OK {
            return Err(DocError::Denied.into());
        }
        let resources: Vec<Resource> = resources.json(1024 * 1024).await?;
        let resource = resources
            .iter()
            .find(|resource| {
                resource.id == self.cloud_id
                    && SCOPES
                        .iter()
                        .all(|scope| resource.scopes.iter().any(|granted| granted == scope))
            })
            .ok_or(DocError::OutOfScope)?;
        if !resource.scopes.iter().all(|scope| read_only(scope)) {
            return Err(DocError::Denied.into());
        }
        let mut verified: Vec<_> = resource
            .scopes
            .iter()
            .filter(|scope| granted.contains(&scope.as_str()))
            .cloned()
            .collect();
        verified.sort_unstable();
        verified.dedup();
        *self.verified_scopes.lock().await = verified;
        Ok(access)
    }
}

async fn exchange(
    http: HttpClient,
    endpoint: Url,
    client_id: String,
    client_secret: SecretRef,
    refresh_token: Zeroizing<String>,
) -> Result<OAuthRotation> {
    check_refresh_token(&refresh_token)?;
    // Mounted secret reads may block. Keep the OAuth connection deadline able
    // to cancel the wait without waiting for filesystem IO to return.
    let client_secret = tokio::task::spawn_blocking(move || client_secret.resolve())
        .await
        .map_err(|_| DocError::Unavailable)??;
    let request = http.request(Method::POST, endpoint).json(&RefreshRequest {
        grant_type: "refresh_token",
        client_id: &client_id,
        client_secret: &client_secret,
        refresh_token: &refresh_token,
    });
    let response = http
        .send_without_token(request, EXCHANGE_TIMEOUT)
        .await
        .map_err(|error| {
            if error == DocError::Invalid {
                DocError::Denied
            } else {
                error
            }
        })?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(DocError::Denied);
    }
    let body = response
        .bytes(64 * 1024)
        .await
        .map_err(|_| DocError::OAuthRebootstrapRequired)?;
    let body = Zeroizing::new(body);
    let response: RefreshResponse =
        serde_json::from_slice(&body).map_err(|_| DocError::OAuthRebootstrapRequired)?;
    check_refresh_token(&response.refresh_token).map_err(|_| DocError::OAuthRebootstrapRequired)?;
    let access = usable_access(response.access_token, response.scope, response.expires_in);
    Ok(OAuthRotation {
        refresh_token: response.refresh_token,
        access,
    })
}

fn usable_access(
    token: Option<Zeroizing<String>>,
    scope: Option<String>,
    expires_in: Option<i64>,
) -> Option<OAuthAccess> {
    let token = token?;
    let scope = scope?;
    let expires_in = expires_in.filter(|seconds| *seconds > 0)?;
    let safe_lifetime = (expires_in.min(MAX_ACCESS_LIFETIME) - 30).max(1);
    let expires_at = Utc::now().checked_add_signed(TimeDelta::try_seconds(safe_lifetime)?)?;
    check_refresh_token(&token).ok()?;
    if scope.len() > MAX_REFRESH_TOKEN_BYTES
        || scope
            .chars()
            .any(|character| character.is_control() && !character.is_ascii_whitespace())
    {
        return None;
    }
    granted_scopes(&scope).ok()?;
    AccessToken::new(&token, expires_at).ok()?;
    Some(OAuthAccess {
        token,
        scope,
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_lifetime_is_capped_at_twenty_four_hours() {
        let access = usable_access(
            Some("fictional-access".to_owned().into()),
            Some(SCOPES.join(" ")),
            Some(i64::MAX),
        )
        .unwrap();
        let remaining = access.expires_at - Utc::now();
        assert!(remaining > TimeDelta::hours(23));
        assert!(remaining <= TimeDelta::hours(24));
    }
}
