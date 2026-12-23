// SPDX-License-Identifier: Apache-2.0

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use munarium_matrix_docsource::{DocError, Result};
use reqwest::{header::HeaderValue, Response, StatusCode, Url};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PSS_SHA256},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{io::AsyncReadExt, time::Instant};
use uuid::Uuid;

use crate::http::{self, Http, Token};

const GRAPH_RESOURCE: &str = "https://graph.microsoft.com/";
const GRAPH_SCOPE: &str = "https://graph.microsoft.com/.default";
const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const MAX_CREDENTIAL_BYTES: usize = 64 * 1024;
pub(crate) const IMDS_ENDPOINT: &str = "http://169.254.169.254/metadata/identity/oauth2/token";

/// An operator-managed credential reference. Read again on token refresh.
pub enum SecretRef {
    Environment(OsString),
    File(PathBuf),
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretRef([redacted])")
    }
}

impl SecretRef {
    async fn read(&self) -> Result<String> {
        let value = match self {
            Self::Environment(name) => std::env::var(name).map_err(|_| DocError::Denied)?,
            Self::File(path) => {
                String::from_utf8(read_file(path).await?).map_err(|_| DocError::Denied)?
            }
        };
        let value = value.trim_end_matches(['\r', '\n']);
        if value.is_empty() || value.len() > MAX_CREDENTIAL_BYTES {
            return Err(DocError::Denied);
        }
        Ok(value.to_owned())
    }
}

/// Microsoft Entra application credentials for the public Graph cloud.
pub enum Auth {
    ClientSecret {
        client_id: Uuid,
        secret: SecretRef,
    },
    Certificate {
        client_id: Uuid,
        certificate_der: PathBuf,
        private_key_pkcs8_der: PathBuf,
    },
    WorkloadIdentity {
        client_id: Uuid,
        assertion: SecretRef,
    },
    /// Azure Container Apps, App Service, or VM IMDS. `None` uses the
    /// system-assigned identity.
    ManagedIdentity {
        client_id: Option<Uuid>,
    },
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Auth([redacted])")
    }
}

impl Auth {
    pub(crate) fn identity(&self) -> String {
        match self {
            Self::ClientSecret { client_id, .. }
            | Self::Certificate { client_id, .. }
            | Self::WorkloadIdentity { client_id, .. } => client_id.to_string(),
            Self::ManagedIdentity {
                client_id: Some(client_id),
            } => client_id.to_string(),
            Self::ManagedIdentity { client_id: None } => "system-assigned".into(),
        }
    }
}

pub(crate) struct Credentials {
    pub(crate) auth: Auth,
    pub(crate) tenant: Uuid,
    pub(crate) authority: Url,
    pub(crate) imds: Url,
    pub(crate) hosted: HostedIdentitySource,
}

pub(crate) enum HostedIdentitySource {
    Environment,
    #[cfg(test)]
    Fixture {
        endpoint: Option<String>,
        header: Option<String>,
    },
}

impl HostedIdentitySource {
    fn get(&self) -> Result<Option<(Url, HeaderValue)>> {
        let (endpoint, header) = match self {
            Self::Environment => (
                optional_env("IDENTITY_ENDPOINT")?,
                optional_env("IDENTITY_HEADER")?,
            ),
            #[cfg(test)]
            Self::Fixture { endpoint, header } => (endpoint.clone(), header.clone()),
        };
        match (endpoint, header) {
            (None, None) => Ok(None),
            (Some(endpoint), Some(header)) if !header.trim().is_empty() => {
                let endpoint = Url::parse(&endpoint).map_err(|_| DocError::Invalid)?;
                let mut header: HeaderValue = header.parse().map_err(|_| DocError::Denied)?;
                header.set_sensitive(true);
                Ok(Some((endpoint, header)))
            }
            _ => Err(DocError::Denied),
        }
    }
}

fn optional_env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(DocError::Denied),
    }
}

impl Credentials {
    pub(crate) async fn refresh(&self, http: &Http, deadline: Instant) -> Result<Token> {
        let reply = match &self.auth {
            Auth::ManagedIdentity { client_id } => match self.hosted.get()? {
                Some((url, header)) => {
                    let response = http
                        .hosted_identity(
                            managed_url(url, "2019-08-01", *client_id)?,
                            header,
                            deadline,
                        )
                        .await?;
                    token_reply(response).await?
                }
                None => {
                    http.imds(
                        managed_url(self.imds.clone(), "2018-02-01", *client_id)?,
                        deadline,
                        token_reply,
                    )
                    .await?
                }
            },
            auth => {
                let endpoint = self
                    .authority
                    .join(&format!("{}/oauth2/v2.0/token", self.tenant))
                    .map_err(|_| DocError::Invalid)?;
                let identity = auth.identity();
                let mut form = vec![
                    ("client_id", identity.as_str()),
                    ("scope", GRAPH_SCOPE),
                    ("grant_type", "client_credentials"),
                ];
                let credential;
                match auth {
                    Auth::ClientSecret { secret, .. } => {
                        credential = secret.read().await?;
                        form.push(("client_secret", &credential));
                    }
                    Auth::Certificate {
                        certificate_der,
                        private_key_pkcs8_der,
                        ..
                    } => {
                        credential = certificate_assertion(
                            &identity,
                            &endpoint,
                            certificate_der,
                            private_key_pkcs8_der,
                        )
                        .await?;
                        form.extend([
                            ("client_assertion_type", ASSERTION_TYPE),
                            ("client_assertion", &credential),
                        ]);
                    }
                    Auth::WorkloadIdentity { assertion, .. } => {
                        credential = assertion.read().await?;
                        form.extend([
                            ("client_assertion_type", ASSERTION_TYPE),
                            ("client_assertion", &credential),
                        ]);
                    }
                    Auth::ManagedIdentity { .. } => return Err(DocError::Invalid),
                }
                token_reply(http.oauth(endpoint, &form, deadline).await?).await?
            }
        };
        if !reply.token_type.eq_ignore_ascii_case("Bearer") {
            return Err(DocError::Denied);
        }
        if matches!(self.auth, Auth::ManagedIdentity { .. }) {
            verify_managed_tenant(&reply.access_token, self.tenant)?;
        }
        Token::new(&reply.access_token, reply.lifetime()?)
    }
}

async fn token_reply(response: Response) -> Result<TokenReply> {
    if response.status() == StatusCode::BAD_REQUEST {
        return Err(DocError::Denied);
    }
    http::json(response).await
}

fn managed_url(mut url: Url, api_version: &str, client_id: Option<Uuid>) -> Result<Url> {
    if url.query().is_some() {
        return Err(DocError::OutOfScope);
    }
    let mut query = url.query_pairs_mut();
    query
        .append_pair("api-version", api_version)
        .append_pair("resource", GRAPH_RESOURCE);
    if let Some(client_id) = client_id {
        query.append_pair("client_id", &client_id.to_string());
    }
    drop(query);
    Ok(url)
}

// Graph tokens are opaque. Reject a readable mismatch as a consistency check
// only. Pass opaque tokens through for Graph to authenticate.
fn verify_managed_tenant(token: &str, expected: Uuid) -> Result<()> {
    if let Some(tid) = readable_tenant(token) {
        if tid.as_str().and_then(|tid| Uuid::parse_str(tid).ok()) != Some(expected) {
            return Err(DocError::OutOfScope);
        }
    }
    Ok(())
}

fn readable_tenant(token: &str) -> Option<serde_json::Value> {
    #[derive(Deserialize)]
    struct Claims {
        tid: Option<serde_json::Value>,
    }

    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if header.is_empty() || signature.is_empty() {
        return None;
    }
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    header.get("alg")?.as_str()?;
    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    claims.tid
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    token_type: String,
    expires_in: Option<Lifetime>,
    expires_on: Option<Lifetime>,
}

impl TokenReply {
    fn lifetime(&self) -> Result<u64> {
        if let Some(lifetime) = &self.expires_in {
            return lifetime.seconds();
        }
        if let Some(expiry) = &self.expires_on {
            let now = u64::try_from(Utc::now().timestamp()).map_err(|_| DocError::Invalid)?;
            return expiry.seconds()?.checked_sub(now).ok_or(DocError::Denied);
        }
        Err(DocError::Denied)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Lifetime {
    Number(u64),
    String(String),
}

impl Lifetime {
    fn seconds(&self) -> Result<u64> {
        match self {
            Self::Number(value) => Ok(*value),
            Self::String(value) => value.parse().map_err(|_| DocError::Denied),
        }
    }
}

async fn read_file(path: &Path) -> Result<Vec<u8>> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| DocError::Denied)?
        .take(MAX_CREDENTIAL_BYTES as u64 + 1);
    let mut data = Vec::new();
    file.read_to_end(&mut data)
        .await
        .map_err(|_| DocError::Denied)?;
    if data.is_empty() || data.len() > MAX_CREDENTIAL_BYTES {
        return Err(DocError::Denied);
    }
    Ok(data)
}

async fn certificate_assertion(
    client: &str,
    endpoint: &Url,
    cert: &Path,
    private_key: &Path,
) -> Result<String> {
    let thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(read_file(cert).await?));
    let private_key =
        RsaKeyPair::from_pkcs8(&read_file(private_key).await?).map_err(|_| DocError::Denied)?;
    let now = Utc::now().timestamp();
    let header = json!({"alg": "PS256", "typ": "JWT", "x5t#S256": thumbprint});
    let claims = json!({"aud": endpoint.as_str(), "iss": client, "sub": client, "jti": Uuid::new_v4(), "nbf": now, "iat": now, "exp": now + 300});
    let signed = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let mut signature = vec![0; private_key.public().modulus_len()];
    private_key
        .sign(
            &RSA_PSS_SHA256,
            &SystemRandom::new(),
            signed.as_bytes(),
            &mut signature,
        )
        .map_err(|_| DocError::Denied)?;
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
}
