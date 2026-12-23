// SPDX-License-Identifier: Apache-2.0

use std::{fmt, path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{engine::general_purpose, Engine};
use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{DocError, Result};
use object_store::{
    client::{CredentialProvider, HttpRequest, HttpRequestBody, HttpService},
    gcp::GcpCredential,
};
use reqwest::{header, Url};
use serde::Deserialize;
use tokio::{sync::Mutex, time::Instant};

use crate::wire::{AuthRoute, Failure, Wire, MAX_AUTH_BYTES};

mod aws;
mod azure;
pub(crate) use aws::AwsIdentity;
pub(crate) use azure::AzureToken;

const GCS_SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_only";
const GCS_METADATA: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";
const GCS_OAUTH: &str = "https://oauth2.googleapis.com/token";

pub(crate) fn url(value: &str) -> Result<Url> {
    let url = endpoint_url(value)?;
    if url.query().is_some() {
        return Err(DocError::Invalid);
    }
    Ok(url)
}

fn endpoint_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| DocError::Invalid)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !matches!(url.scheme(), "https" | "http")
    {
        return Err(DocError::Invalid);
    }
    Ok(url)
}

fn env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(std::env::VarError::NotUnicode(_)) => Err(DocError::Invalid),
        Err(std::env::VarError::NotPresent) => Ok(None),
    }
}

/// An explicit GCS identity choice. GKE Workload Identity uses the metadata
/// route. Service-account key files or environment variables are resolved
/// from references at refresh time.
#[derive(Clone)]
pub enum GcsAuth {
    Metadata,
    ServiceAccount {
        credential_ref: String,
    },
    /// File-based federation using a projected OIDC subject token. Grant the
    /// federated principal access directly on the bucket.
    WorkloadIdentity {
        audience: String,
        subject_token_file: PathBuf,
    },
}

#[derive(Clone)]
pub(crate) enum GoogleToken {
    Metadata(Url),
    Key {
        endpoint: Url,
        reference: String,
    },
    Federation {
        endpoint: Url,
        audience: String,
        subject_token_file: PathBuf,
    },
}

impl GoogleToken {
    pub(crate) fn new(config: GcsAuth) -> Result<Self> {
        match config {
            GcsAuth::Metadata => Ok(Self::Metadata(url(GCS_METADATA)?)),
            GcsAuth::ServiceAccount { credential_ref } => {
                match credential_ref.split_once(':') {
                    Some(("env", name))
                        if !name.is_empty()
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                            && !name.as_bytes()[0].is_ascii_digit() => {}
                    Some(("file", path)) if !path.trim().is_empty() && !path.contains('\0') => {}
                    _ => return Err(DocError::Invalid),
                }
                Ok(Self::Key {
                    endpoint: url(GCS_OAUTH)?,
                    reference: credential_ref,
                })
            }
            GcsAuth::WorkloadIdentity {
                audience,
                subject_token_file,
            } => {
                if !audience.starts_with("//iam.googleapis.com/projects/")
                    || subject_token_file.as_os_str().is_empty()
                {
                    return Err(DocError::Invalid);
                }
                Ok(Self::Federation {
                    endpoint: url("https://sts.googleapis.com/v1/token")?,
                    audience,
                    subject_token_file,
                })
            }
        }
    }

    pub(crate) fn route(&self) -> AuthRoute {
        match self {
            Self::Metadata(endpoint) => AuthRoute::Get(endpoint.clone()),
            Self::Key { endpoint, .. } | Self::Federation { endpoint, .. } => {
                AuthRoute::Post(endpoint.clone())
            }
        }
    }

    fn endpoint(&self) -> &Url {
        match self {
            Self::Metadata(endpoint)
            | Self::Key { endpoint, .. }
            | Self::Federation { endpoint, .. } => endpoint,
        }
    }

    async fn request(&self) -> Result<HttpRequest> {
        match self {
            Self::Metadata(endpoint) => {
                let mut endpoint = endpoint.clone();
                endpoint
                    .query_pairs_mut()
                    .append_pair("scopes", GCS_SCOPE)
                    .append_pair("enforce_scopes", "true");
                http::Request::get(endpoint.as_str())
                    .header("Metadata-Flavor", "Google")
                    .body(HttpRequestBody::empty())
                    .map_err(|_| DocError::Invalid)
            }
            Self::Key {
                endpoint,
                reference,
            } => {
                let secret = match reference.strip_prefix("env:") {
                    Some(name) => env(name)?.ok_or(DocError::Denied)?,
                    None => {
                        secret_file(reference.strip_prefix("file:").ok_or(DocError::Invalid)?)
                            .await?
                    }
                };
                let assertion = assertion(&secret)?;
                post_form(
                    endpoint,
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                        ("assertion", &assertion),
                    ],
                )
            }
            Self::Federation {
                endpoint,
                audience,
                subject_token_file,
            } => {
                let token = secret_file(subject_token_file).await?;
                post_form(
                    endpoint,
                    &[
                        (
                            "grant_type",
                            "urn:ietf:params:oauth:grant-type:token-exchange",
                        ),
                        ("audience", audience),
                        ("scope", GCS_SCOPE),
                        (
                            "requested_token_type",
                            "urn:ietf:params:oauth:token-type:access_token",
                        ),
                        ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
                        ("subject_token", token.trim()),
                    ],
                )
            }
        }
    }
}

#[async_trait]
impl RefreshCredential for GoogleToken {
    type Credential = GcpCredential;

    async fn refresh(&self, wire: &Wire) -> TokenResult<Self::Credential> {
        wire.check_auth(self.endpoint())?;
        let bytes = auth_response(wire, self.request().await?).await?;
        let token: TimedBearer = serde_json::from_slice(&bytes).map_err(|_| DocError::Invalid)?;
        let expiry = ttl(token.expires_in.map(Duration::from_secs))?;
        Ok((
            expiry,
            GcpCredential {
                bearer: token.token.into_access_token()?,
            },
        ))
    }
}

type TokenResult<T> = std::result::Result<(Instant, T), Failure>;

#[async_trait]
pub(crate) trait RefreshCredential: Send + Sync {
    type Credential: Send + Sync;

    async fn refresh(&self, wire: &Wire) -> TokenResult<Self::Credential>;
}

pub(crate) struct Credentials<T: RefreshCredential> {
    wire: Wire,
    source: T,
    cache: Mutex<Option<(Instant, Arc<T::Credential>)>>,
}

impl<T: RefreshCredential> Credentials<T> {
    pub(crate) fn new(wire: Wire, source: T) -> Arc<Self> {
        Arc::new(Self {
            wire,
            source,
            cache: Mutex::new(None),
        })
    }

    async fn credential(&self) -> std::result::Result<Arc<T::Credential>, Failure> {
        let mut cache = self.cache.lock().await;
        if let Some((expires, credential)) = cache.as_ref() {
            if *expires > Instant::now() + Duration::from_secs(30) {
                return Ok(credential.clone());
            }
        }
        let (expiry, credential) = self.source.refresh(&self.wire).await?;
        let credential = Arc::new(credential);
        *cache = Some((expiry, credential.clone()));
        Ok(credential)
    }
}

impl<T: RefreshCredential> fmt::Debug for Credentials<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials").finish_non_exhaustive()
    }
}

#[async_trait]
impl<T: RefreshCredential> CredentialProvider for Credentials<T> {
    type Credential = T::Credential;

    async fn get_credential(&self) -> object_store::Result<Arc<Self::Credential>> {
        self.credential()
            .await
            .map_err(|source| object_store::Error::Generic {
                store: "object-store document source",
                source: Box::new(source),
            })
    }
}

async fn auth_response(wire: &Wire, request: HttpRequest) -> std::result::Result<Vec<u8>, Failure> {
    let response = wire.call(request).await.map_err(Failure::from_http)?;
    let body = response
        .into_body()
        .bytes()
        .await
        .map_err(Failure::from_http)?;
    Ok(body.to_vec())
}

#[derive(Deserialize)]
struct Bearer {
    access_token: String,
    token_type: Option<String>,
}

impl Bearer {
    fn into_access_token(self) -> Result<String> {
        if self
            .token_type
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("Bearer"))
            || !visible_ascii(&self.access_token)
        {
            return Err(DocError::Denied);
        }
        Ok(self.access_token)
    }
}

#[derive(Deserialize)]
struct TimedBearer {
    #[serde(flatten)]
    token: Bearer,
    expires_in: Option<u64>,
}

fn visible_ascii(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn ttl(duration: Option<Duration>) -> Result<Instant> {
    let Some(duration) = duration else {
        return Ok(Instant::now());
    };
    if duration.is_zero() {
        return Err(DocError::Denied);
    }
    Instant::now()
        .checked_add(duration)
        .ok_or(DocError::Invalid)
}

fn expires_at(expiry: DateTime<Utc>) -> Result<Instant> {
    let duration = (expiry - Utc::now())
        .to_std()
        .map_err(|_| DocError::Denied)?;
    ttl(Some(duration))
}

#[derive(Clone)]
pub(crate) enum Secret {
    File(PathBuf),
    Env(&'static str),
}

impl Secret {
    async fn resolve(&self) -> Result<String> {
        match self {
            Self::File(file) => secret_file(file).await,
            Self::Env(name) => env(name)?.ok_or(DocError::Denied),
        }
    }
}

#[derive(Deserialize)]
struct Key {
    client_email: String,
    private_key: String,
    private_key_id: Option<String>,
}

async fn secret_file(path: impl AsRef<std::path::Path>) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| DocError::Denied)?;
    let mut bytes = Vec::new();
    file.take(MAX_AUTH_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| DocError::Denied)?;
    if bytes.len() > MAX_AUTH_BYTES {
        return Err(DocError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| DocError::Invalid)
}

fn assertion(secret: &str) -> Result<String> {
    let key: Key = serde_json::from_str(secret).map_err(|_| DocError::Invalid)?;
    let pem = key
        .private_key
        .lines()
        .filter(|line| {
            !matches!(
                *line,
                "-----BEGIN PRIVATE KEY-----" | "-----END PRIVATE KEY-----"
            )
        })
        .collect::<String>();
    let der = general_purpose::STANDARD
        .decode(pem)
        .map_err(|_| DocError::Invalid)?;
    let key_pair = ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| DocError::Invalid)?;
    let now = Utc::now().timestamp();
    let mut jwt_header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
    if let Some(kid) = key.private_key_id {
        jwt_header["kid"] = kid.into();
    }
    let claims = serde_json::json!({
        "iss": key.client_email, "scope": GCS_SCOPE, "aud": GCS_OAUTH, "iat": now, "exp": now + 3600
    });
    let encoding = general_purpose::URL_SAFE_NO_PAD;
    let message = format!(
        "{}.{}",
        encoding.encode(jwt_header.to_string()),
        encoding.encode(claims.to_string())
    );
    let mut signature = vec![0; key_pair.public().modulus_len()];
    key_pair
        .sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &ring::rand::SystemRandom::new(),
            message.as_bytes(),
            &mut signature,
        )
        .map_err(|_| DocError::Invalid)?;
    Ok(format!("{message}.{}", encoding.encode(signature)))
}

fn post_form(endpoint: &Url, fields: &[(&str, &str)]) -> Result<HttpRequest> {
    let mut url = Url::parse("https://example.com").expect("valid form serializer origin");
    url.query_pairs_mut().extend_pairs(fields);
    let payload = url.query().unwrap_or_default().as_bytes().to_vec();
    http::Request::post(endpoint.as_str())
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(payload.into())
        .map_err(|_| DocError::Invalid)
}
