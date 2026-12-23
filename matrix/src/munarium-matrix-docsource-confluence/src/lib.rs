// SPDX-License-Identifier: Apache-2.0
//! Read-only Confluence Cloud pages, blog posts and attachments.

#![forbid(unsafe_code)]

use std::{future::Future, sync::Arc, time::Duration};

use async_trait::async_trait;
use munarium_matrix_docsource::{
    http::{EgressPolicy, HttpClient, RetryPolicy},
    AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocError, DocLimits,
    DocPosture, DocumentListing, DocumentListingWithProvenance, DocumentRef, DocumentSource,
    DocumentSyncPage, FetchedDocument, KnownDocument, KnownDocumentLookup, Result,
};
use reqwest::Url;
use sha2::{Digest, Sha256};
use tokio::{sync::Mutex, time::Instant};

mod acl;
mod api;
mod auth;
mod markdown;
mod scan;

pub use auth::{
    check_refresh_token, verify_oauth_session, Authentication, OAuthAccess, OAuthRefreshStore,
    OAuthRotation, OAuthSession, RefreshExchange, SecretRef, EXCHANGE_TIMEOUT,
    MAX_REFRESH_TOKEN_BYTES,
};
use auth::{OAuth, TIMEOUT};

#[derive(Clone)]
pub enum SpaceSelector {
    Key(String),
    Id(u64),
}

pub enum Site {
    /// An Atlassian Cloud ID. Required for OAuth and scoped API tokens.
    Cloud(uuid::Uuid),
    /// The tenant's `*.atlassian.net` host for a classic API token.
    Classic(String),
}

pub struct Config {
    pub site: Site,
    pub space: SpaceSelector,
    /// A nonsecret identifier for the configured credential's visibility.
    /// Change it if the source is switched to a different Atlassian identity.
    pub credential_identity: String,
    pub allow_hosts: Vec<String>,
    pub auth: Authentication,
    /// How often a terminal cursor starts a full reconciliation. Zero always scans fully.
    pub full_scan_interval: Duration,
    pub retry: RetryPolicy,
}

pub struct Confluence {
    base: Url,
    http: HttpClient,
    auth: RequestAuth,
    space: SpaceSelector,
    binding: String,
    scope_prefix: String,
    full_scan_interval: Duration,
    quota_reset: Mutex<Option<Instant>>,
}

enum RequestAuth {
    Basic { email: SecretRef, token: SecretRef },
    OAuth(Arc<OAuth>),
}

tokio::task_local! {
    static READ_DEADLINE: Instant;
}

async fn within<T>(timeout: Duration, read: impl Future<Output = Result<T>>) -> Result<T> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(DocError::Invalid)?;
    tokio::time::timeout_at(deadline, READ_DEADLINE.scope(deadline, read))
        .await
        .map_err(|_| DocError::Unavailable)?
}

fn request_timeout() -> Duration {
    READ_DEADLINE.with(|deadline| {
        deadline
            .saturating_duration_since(Instant::now())
            .min(TIMEOUT)
    })
}

impl std::fmt::Debug for Confluence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Confluence").finish_non_exhaustive()
    }
}

impl Confluence {
    pub fn new(config: Config) -> Result<Self> {
        let base = match &config.site {
            Site::Cloud(id) if !id.is_nil() => {
                format!("https://api.atlassian.com/ex/confluence/{id}/wiki/")
            }
            Site::Classic(host) if !matches!(config.auth, Authentication::OAuth { .. }) => {
                let label = host
                    .strip_suffix(".atlassian.net")
                    .ok_or(DocError::Invalid)?;
                if !safe_key(label) || label.contains(['_', '~']) {
                    return Err(DocError::Invalid);
                }
                format!("https://{host}/wiki/")
            }
            _ => return Err(DocError::Invalid),
        };
        Self::open(
            config,
            base.parse().map_err(|_| DocError::Invalid)?,
            "https://auth.atlassian.com/oauth/token"
                .parse()
                .map_err(|_| DocError::Invalid)?,
        )
    }

    fn open(config: Config, base: Url, token_endpoint: Url) -> Result<Self> {
        let selector = match &config.space {
            SpaceSelector::Id(id) if *id > 0 && i64::try_from(*id).is_ok() => format!("id:{id}"),
            SpaceSelector::Key(key) if safe_key(key) => format!("key:{key}"),
            _ => return Err(DocError::Invalid),
        };
        if !safe_key(&config.credential_identity) {
            return Err(DocError::Invalid);
        }
        let egress = EgressPolicy::new(config.allow_hosts);
        egress.check(&base)?;
        let resources_endpoint = base
            .join("/oauth/token/accessible-resources")
            .map_err(|_| DocError::Invalid)?;
        let mut http = HttpClient::new(egress.clone(), config.retry)?;
        let auth = match config.auth {
            Authentication::ApiToken { email, token } => RequestAuth::Basic { email, token },
            Authentication::OAuth {
                client_id,
                client_secret,
                refresh_tokens,
            } => {
                let Site::Cloud(cloud_id) = config.site else {
                    return Err(DocError::Invalid);
                };
                egress.check(&token_endpoint)?;
                let oauth = Arc::new(OAuth {
                    http: http.clone(),
                    endpoint: token_endpoint,
                    resources_endpoint,
                    cloud_id,
                    client_id,
                    client_secret,
                    refresh_tokens,
                    verified_scopes: Mutex::new(Vec::new()),
                    last_generation: Mutex::new(None),
                });
                http = http.with_token_provider(base.clone(), oauth.clone())?;
                RequestAuth::OAuth(oauth)
            }
        };
        let tenant = hex::encode(Sha256::digest(base.as_str()));
        let binding = hex::encode(Sha256::digest(format!(
            "{tenant}\n{selector}\n{}\n{}",
            config.credential_identity,
            matches!(auth, RequestAuth::OAuth(_))
        )));
        Ok(Self {
            base,
            http,
            auth,
            space: config.space,
            binding,
            scope_prefix: format!("confluence:{tenant}:"),
            full_scan_interval: config.full_scan_interval,
            quota_reset: Mutex::new(None),
        })
    }

    fn scope(&self, space: &str) -> String {
        format!("{}{space}", self.scope_prefix)
    }
}

fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'~'))
}

#[async_trait]
impl DocumentSource for Confluence {
    fn kind(&self) -> &'static str {
        "confluence"
    }

    fn connector_version(&self) -> &'static str {
        "confluence@1"
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FullEnumeration,
            acl_support: AclSupport::Inherited,
            native_export: true,
            version_pinning: true,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        within(TIMEOUT, async {
            let space = self.resolve_space().await?;
            let oauth = matches!(self.auth, RequestAuth::OAuth(_));
            let warning = if oauth {
                "Confluence ACL coverage depends on visible user and group grants."
            } else {
                "API-token granted scopes are unverified. Confluence ACL coverage depends on visible user and group grants."
            };
            Ok(DocPosture {
                identity: self.scope(&space.id),
                granted_scopes: match &self.auth {
                    RequestAuth::OAuth(provider) => provider.verified_scopes.lock().await.clone(),
                    RequestAuth::Basic { .. } => vec![],
                },
                read_only_proven: oauth,
                warning: Some(warning.to_owned()),
            })
        })
        .await
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        Ok(self
            .list_page(cursor, limits, &mut NoKnownDocuments)
            .await?
            .page)
    }

    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        Ok(self
            .list_page_with_provenance(cursor, limits, known)
            .await?
            .listing)
    }

    async fn list_page_with_provenance(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListingWithProvenance> {
        Ok(self.list_sync_page(cursor, limits, known).await?.listing)
    }

    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        within(limits.timeout, self.scan(cursor, limits.max_items, known)).await
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        within(limits.timeout, self.fetch_document(item, limits.max_bytes)).await
    }
}

struct NoKnownDocuments;

#[async_trait]
impl KnownDocumentLookup for NoKnownDocuments {
    async fn lookup(&mut self, _: &str) -> Result<Option<KnownDocument>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
