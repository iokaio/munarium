// SPDX-License-Identifier: Apache-2.0

use std::{fmt, io::Read};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{DateTime, Duration, Utc};
use munarium_matrix_docsource::{DocError, Result};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    Url,
};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::http::{at, bearer, json, Failure, Http, METADATA_HOST, METADATA_IP, TOKEN_PATH};

const JWT_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const JWT_AUDIENCE: &str = "https://oauth2.googleapis.com/token";
const STS_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const STS_ACCESS_TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
const STS_JWT: &str = "urn:ietf:params:oauth:token-type:jwt";
const IAM_SCOPE: &str = "https://www.googleapis.com/auth/iam";
const SECRET_LIMIT: usize = 64 * 1024;

/// The sole Drive OAuth scope requested by the connector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveAccess {
    Content,
    MetadataOnly,
}

impl DriveAccess {
    pub(crate) fn scope(self) -> &'static str {
        match self {
            Self::Content => "https://www.googleapis.com/auth/drive.readonly",
            Self::MetadataOnly => "https://www.googleapis.com/auth/drive.metadata.readonly",
        }
    }
}

#[derive(Clone)]
pub enum DriveAuth {
    ServiceAccount {
        client_email: String,
        private_key_ref: String,
        delegated_subject: Option<String>,
    },
    ComputeMetadata,
    /// Exchange the GKE metadata credential for a Drive-scoped IAM service
    /// account token. GKE's metadata API does not document scope downscoping.
    GkeMetadata {
        service_account: String,
    },
    CloudRunMetadata {
        service_account: String,
    },
    WorkloadIdentity {
        audience: String,
        subject_token_ref: String,
        service_account: String,
    },
}

impl fmt::Debug for DriveAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DriveAuth([redacted])")
    }
}

pub(crate) struct Endpoints {
    pub drive: Url,
    pub oauth: Url,
    pub metadata: Url,
    pub metadata_fallback: Url,
    pub cloud_run_metadata: Url,
    pub iam: Url,
    pub sts: Url,
}

impl Endpoints {
    pub fn google() -> Self {
        Self {
            drive: "https://www.googleapis.com/drive/v3/".parse().unwrap(),
            oauth: JWT_AUDIENCE.parse().unwrap(),
            metadata: metadata_url(METADATA_HOST),
            metadata_fallback: metadata_url(METADATA_IP),
            cloud_run_metadata: metadata_url(METADATA_HOST),
            iam: "https://iamcredentials.googleapis.com/v1/".parse().unwrap(),
            sts: "https://sts.googleapis.com/v1/token".parse().unwrap(),
        }
    }
}

fn metadata_url(host: &str) -> Url {
    format!("http://{host}{TOKEN_PATH}").parse().unwrap()
}

pub(crate) struct Token {
    pub bearer: HeaderValue,
    pub expires: DateTime<Utc>,
}

#[derive(Deserialize)]
struct OAuthToken {
    #[serde(default)]
    access_token: String,
    expires_in: Option<u32>,
    token_type: Option<String>,
}

impl OAuthToken {
    fn into_token(mut self) -> Result<Token> {
        let value = Zeroizing::new(std::mem::take(&mut self.access_token));
        if self
            .token_type
            .as_deref()
            .is_none_or(|kind| !kind.eq_ignore_ascii_case("bearer"))
        {
            return Err(DocError::Denied);
        }
        let lifetime = self
            .expires_in
            .filter(|expiry| *expiry > 0)
            .ok_or(DocError::Denied)?;
        Ok(Token {
            bearer: bearer(&value)?,
            expires: Utc::now() + Duration::seconds(i64::from(lifetime)),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IamToken {
    #[serde(default)]
    access_token: String,
    expire_time: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct StsToken {
    #[serde(flatten)]
    token: OAuthToken,
    issued_token_type: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StsRequest<'a> {
    grant_type: &'static str,
    audience: &'a str,
    scope: &'static str,
    requested_token_type: &'static str,
    subject_token: &'a str,
    subject_token_type: &'static str,
}

impl DriveAuth {
    pub(crate) async fn issue(
        &self,
        http: &Http,
        endpoints: &Endpoints,
        access: DriveAccess,
        deadline: Instant,
    ) -> Result<Token> {
        match self {
            Self::ServiceAccount {
                client_email,
                private_key_ref,
                delegated_subject,
            } => {
                http.check(&endpoints.oauth, false)?;
                let key_ref = private_key_ref.clone();
                let issuer = client_email.clone();
                let subject = delegated_subject.clone();
                let jwt = tokio::task::spawn_blocking(move || {
                    let pem = resolve_secret(&key_ref)?;
                    assertion(
                        &pem,
                        &issuer,
                        subject.as_deref(),
                        access,
                        Utc::now().timestamp(),
                    )
                })
                .await
                .map_err(|_| DocError::Unavailable)??;
                let request = http
                    .client
                    .post(endpoints.oauth.clone())
                    .form(&[("grant_type", JWT_GRANT), ("assertion", jwt.as_str())]);
                let response = http
                    .send(request, deadline, false)
                    .await
                    .map_err(token_error)?;
                json::<OAuthToken>(response, SECRET_LIMIT as u64)
                    .await?
                    .into_token()
            }
            Self::ComputeMetadata => {
                metadata_token(
                    http,
                    &endpoints.metadata,
                    Some(&endpoints.metadata_fallback),
                    Some(access),
                    deadline,
                )
                .await
            }
            Self::GkeMetadata { service_account } | Self::CloudRunMetadata { service_account } => {
                let iam = iam_endpoint(http, endpoints, service_account)?;
                let (metadata_url, fallback) = match self {
                    Self::CloudRunMetadata { .. } => (&endpoints.cloud_run_metadata, None),
                    _ => (&endpoints.metadata, Some(&endpoints.metadata_fallback)),
                };
                let metadata = metadata_token(http, metadata_url, fallback, None, deadline).await?;
                impersonate(http, iam, metadata.bearer, access, deadline).await
            }
            Self::WorkloadIdentity {
                audience,
                subject_token_ref,
                service_account,
            } => {
                validate_audience(audience)?;
                let iam = iam_endpoint(http, endpoints, service_account)?;
                http.check(&endpoints.sts, false)?;
                let reference = subject_token_ref.clone();
                let subject_token = tokio::task::spawn_blocking(move || resolve_secret(&reference))
                    .await
                    .map_err(|_| DocError::Unavailable)??;
                let subject_token = subject_token.trim();
                if subject_token.is_empty()
                    || subject_token.bytes().any(|byte| byte.is_ascii_whitespace())
                {
                    return Err(DocError::Denied);
                }
                let request = http.client.post(endpoints.sts.clone()).json(&StsRequest {
                    grant_type: STS_GRANT,
                    audience,
                    scope: IAM_SCOPE,
                    requested_token_type: STS_ACCESS_TOKEN,
                    subject_token,
                    subject_token_type: STS_JWT,
                });
                let response = http
                    .send(request, deadline, false)
                    .await
                    .map_err(token_error)?;
                let token = json::<StsToken>(response, SECRET_LIMIT as u64).await?;
                if token.issued_token_type.as_deref() != Some(STS_ACCESS_TOKEN) {
                    return Err(DocError::Denied);
                }
                impersonate(
                    http,
                    iam,
                    token.token.into_token()?.bearer,
                    access,
                    deadline,
                )
                .await
            }
        }
    }
}

fn validate_audience(audience: &str) -> Result<()> {
    let parts: Vec<_> = audience.split('/').collect();
    match parts.as_slice() {
        ["", "", "iam.googleapis.com", "projects", project, "locations", "global", "workloadIdentityPools", pool, "providers", provider]
            if !project.is_empty() && project.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            crate::model::check_id(pool)?;
            crate::model::check_id(provider)
        }
        _ => Err(DocError::Invalid),
    }
}

fn iam_endpoint(http: &Http, endpoints: &Endpoints, service_account: &str) -> Result<Url> {
    if !service_account.ends_with(".gserviceaccount.com")
        || !service_account
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'@' | b'.' | b'-' | b'_'))
    {
        return Err(DocError::Invalid);
    }
    let method = format!("{service_account}:generateAccessToken");
    let url = at(
        &endpoints.iam,
        &["projects", "-", "serviceAccounts", &method],
    );
    http.check(&url, false)?;
    Ok(url)
}

async fn impersonate(
    http: &Http,
    url: Url,
    bearer_header: HeaderValue,
    access: DriveAccess,
    deadline: Instant,
) -> Result<Token> {
    let request = http
        .client
        .post(url)
        .header(AUTHORIZATION, bearer_header)
        .json(&serde_json::json!({ "scope": [access.scope()] }));
    let response = http
        .send(request, deadline, false)
        .await
        .map_err(token_error)?;
    let token = json::<IamToken>(response, SECRET_LIMIT as u64).await?;
    let value = Zeroizing::new(token.access_token);
    Ok(Token {
        bearer: bearer(&value)?,
        expires: token.expire_time.ok_or(DocError::Denied)?,
    })
}

async fn metadata_token(
    http: &Http,
    url: &Url,
    fallback: Option<&Url>,
    access: Option<DriveAccess>,
    deadline: Instant,
) -> Result<Token> {
    let request = |url: &Url| {
        let request = http
            .client
            .get(url.clone())
            .header("Metadata-Flavor", "Google");
        match access {
            Some(access) => {
                request.query(&[("enforce_scopes", "true"), ("scopes", access.scope())])
            }
            None => request,
        }
    };
    let response = match (http.send(request(url), deadline, true).await, fallback) {
        (Err(Failure::Connect), Some(ip)) => http.send(request(ip), deadline, true).await,
        (Err(Failure::Source(DocError::OutOfScope)), Some(ip))
            if url.host_str() == Some(METADATA_HOST) =>
        {
            http.send(request(ip), deadline, true).await
        }
        (result, _) => result,
    }
    .map_err(token_error)?;
    json::<OAuthToken>(response, SECRET_LIMIT as u64)
        .await?
        .into_token()
}

fn token_error(error: crate::http::Failure) -> DocError {
    match DocError::from(error) {
        DocError::Invalid => DocError::Denied,
        error => error,
    }
}

fn resolve_secret(reference: &str) -> Result<Zeroizing<String>> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(DocError::Denied);
    }
    let key = if let Some(path) = reference.strip_prefix("file:") {
        let file = std::fs::File::open(path).map_err(|_| DocError::Denied)?;
        let mut key = Zeroizing::new(String::new());
        file.take((SECRET_LIMIT + 1) as u64)
            .read_to_string(&mut key)
            .map_err(|_| DocError::Denied)?;
        key
    } else {
        let name = match reference.strip_prefix("env:") {
            Some(name) => name.to_owned(),
            None => format!(
                "MUNARIUM_MATRIX_SECRET_{}",
                reference.to_uppercase().replace('-', "_")
            ),
        };
        Zeroizing::new(std::env::var(name).map_err(|_| DocError::Denied)?)
    };
    if key.is_empty() || key.len() > SECRET_LIMIT {
        return Err(DocError::Denied);
    }
    Ok(key)
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    sub: Option<&'a str>,
    scope: &'static str,
    aud: &'static str,
    iat: i64,
    exp: i64,
}

pub(crate) fn assertion(
    pem: &str,
    issuer: &str,
    subject: Option<&str>,
    access: DriveAccess,
    now: i64,
) -> Result<Zeroizing<String>> {
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PRIVATE KEY-----")
        .and_then(|key| key.strip_suffix("-----END PRIVATE KEY-----"))
        .ok_or(DocError::Denied)?;
    let encoded = Zeroizing::new(body.split_ascii_whitespace().collect::<String>());
    let der = Zeroizing::new(
        STANDARD
            .decode(encoded.as_bytes())
            .map_err(|_| DocError::Denied)?,
    );
    let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| DocError::Denied)?;
    let claims = Claims {
        iss: issuer,
        sub: subject,
        scope: access.scope(),
        aud: JWT_AUDIENCE,
        iat: now,
        exp: now + 3600,
    };
    let claims = serde_json::to_vec(&claims).map_err(|_| DocError::Invalid)?;
    let mut jwt = Zeroizing::new(URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#));
    jwt.push('.');
    URL_SAFE_NO_PAD.encode_string(claims, &mut jwt);
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        jwt.as_bytes(),
        &mut signature,
    )
    .map_err(|_| DocError::Denied)?;
    jwt.push('.');
    URL_SAFE_NO_PAD.encode_string(signature, &mut jwt);
    Ok(jwt)
}
