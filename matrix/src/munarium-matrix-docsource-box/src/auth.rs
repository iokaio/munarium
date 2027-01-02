// SPDX-License-Identifier: Apache-2.0
use std::{sync::Arc, time::Duration};

use munarium_matrix_docsource::{DocError, Result};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    Method, StatusCode, Url,
};
use serde::Deserialize;
use tokio::{sync::Mutex, time::Instant};

use crate::{
    transport::{self, Transport},
    BoxConfig, BoxSubject, SecretResolver,
};

pub(crate) struct Credentials {
    http: Transport,
    base: Url,
    config: BoxConfig,
    resolve: Arc<SecretResolver>,
    cached: Mutex<Option<Arc<AccessToken>>>,
}

pub(crate) struct AccessToken {
    pub(crate) bearer: HeaderValue,
    pub(crate) scopes: Vec<String>,
    refresh_at: Instant,
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken([redacted])")
    }
}

#[derive(Deserialize)]
struct Token {
    access_token: Option<String>,
    expires_in: Option<i64>,
    token_type: Option<String>,
    // Box can return resource scopes for a restricted token. Refuse unexpected
    // scopes if present. An empty list does not attest to the app's scopes.
    restricted_to: Option<Vec<ResourceScope>>,
}

#[derive(Deserialize)]
struct ResourceScope {
    scope: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Identity {
    id: Option<String>,
    enterprise: Option<Enterprise>,
}

#[derive(Deserialize)]
struct Enterprise {
    id: Option<String>,
}

impl Identity {
    pub(crate) fn verify(&self, config: &BoxConfig) -> Result<()> {
        if self.id.as_deref() != Some(config.user_id.as_str())
            || self.enterprise.as_ref().and_then(|e| e.id.as_deref())
                != Some(config.enterprise_id.as_str())
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }
}

impl Credentials {
    pub(crate) fn new(
        http: Transport,
        base: Url,
        config: BoxConfig,
        resolve: Arc<SecretResolver>,
    ) -> Self {
        Self {
            http,
            base,
            config,
            resolve,
            cached: Mutex::new(None),
        }
    }

    pub(crate) async fn token(
        &self,
        rejected: Option<&Arc<AccessToken>>,
        deadline: Instant,
    ) -> Result<Arc<AccessToken>> {
        let mut slot = self.cached.lock().await;
        if let Some(token) = slot.as_ref().filter(|token| {
            token.refresh_at > Instant::now()
                && !rejected.is_some_and(|old| Arc::ptr_eq(old, token))
        }) {
            return Ok(token.clone());
        }
        let token = Arc::new(self.refresh(deadline).await?);
        *slot = Some(token.clone());
        Ok(token)
    }

    async fn refresh(&self, deadline: Instant) -> Result<AccessToken> {
        let endpoint = self
            .base
            .join("oauth2/token")
            .map_err(|_| DocError::Invalid)?;
        self.http.check(&endpoint)?;
        let resolve = self.resolve.clone();
        let reference = self.config.client_secret_ref.clone();
        let secret = tokio::task::spawn_blocking(move || resolve(&reference))
            .await
            .map_err(|_| DocError::Unavailable)??;
        if secret.trim().is_empty() {
            return Err(DocError::Denied);
        }
        let (subject_type, subject_id) = match self.config.subject {
            BoxSubject::ServiceAccount => ("enterprise", self.config.enterprise_id.as_str()),
            BoxSubject::ManagedUser => ("user", self.config.user_id.as_str()),
        };
        // Reissuing a CCG request changes no source content or permissions.
        let request = self.http.request(Method::POST, endpoint).form(&[
            ("grant_type", "client_credentials"),
            ("client_id", &self.config.client_id),
            ("client_secret", &secret),
            ("box_subject_type", subject_type),
            ("box_subject_id", subject_id),
        ]);
        let response = self.http.send(request, deadline, false).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Denied);
        }
        let received = Instant::now();
        let token: Token = transport::json(response, 64 * 1024).await?;
        if token
            .token_type
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer"))
            || token.restricted_to.iter().flatten().any(|grant| {
                !matches!(
                    grant.scope.as_deref(),
                    Some(
                        "root_readonly"
                            | "root_readwrite"
                            | "item_read"
                            | "item_download"
                            | "item_preview"
                    )
                )
            })
        {
            return Err(DocError::Denied);
        }
        let bearer = token.access_token.ok_or(DocError::Denied)?;
        // Box's authentication guide gives access tokens a 60-minute lifetime.
        let lifetime = Duration::from_secs(
            u64::try_from(token.expires_in.unwrap_or(3600)).map_err(|_| DocError::Invalid)?,
        );
        if lifetime.is_zero()
            || bearer.is_empty()
            || bearer.bytes().any(|byte| byte.is_ascii_whitespace())
        {
            return Err(DocError::Denied);
        }
        let refresh_at = received
            .checked_add(refresh_after(lifetime))
            .ok_or(DocError::Invalid)?;

        // Perform this check for every newly issued bearer, including after a
        // 401, before caching the token for use by reads.
        let mut header =
            HeaderValue::from_str(&format!("Bearer {bearer}")).map_err(|_| DocError::Invalid)?;
        header.set_sensitive(true);
        let who = self
            .http
            .request(
                Method::GET,
                self.base
                    .join("2.0/users/me")
                    .map_err(|_| DocError::Invalid)?,
            )
            .query(&[("fields", "id,enterprise")])
            .header(AUTHORIZATION, header.clone());
        let response = self.http.send(who, deadline, false).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Denied);
        }
        transport::json::<Identity>(response, 64 * 1024)
            .await?
            .verify(&self.config)?;
        if received.checked_add(lifetime).ok_or(DocError::Invalid)? <= Instant::now() {
            return Err(DocError::Denied);
        }
        Ok(AccessToken {
            bearer: header,
            refresh_at,
            scopes: token
                .restricted_to
                .into_iter()
                .flatten()
                .filter_map(|restriction| restriction.scope)
                .collect(),
        })
    }
}

pub(crate) fn refresh_after(lifetime: Duration) -> Duration {
    lifetime
        - if lifetime > Duration::from_secs(60) {
            Duration::from_secs(60)
        } else {
            lifetime / 2
        }
}
