// SPDX-License-Identifier: Apache-2.0

use object_store::aws::{AmazonS3Builder, AwsCredential};

use super::*;

#[derive(Clone)]
pub(crate) enum AwsIdentity {
    Web {
        endpoint: Url,
        file: PathBuf,
        role: String,
        session: String,
    },
    Container {
        endpoint: Url,
        authorization: Option<Secret>,
    },
    ImdsV2(Url),
}

impl AwsIdentity {
    pub(crate) fn from_env(region: &str) -> Result<Self> {
        Self::from_settings(region, env)
    }

    pub(crate) fn from_settings(
        region: &str,
        setting: impl Fn(&str) -> Result<Option<String>>,
    ) -> Result<Self> {
        match (
            setting("AWS_WEB_IDENTITY_TOKEN_FILE")?,
            setting("AWS_ROLE_ARN")?,
        ) {
            (Some(file), Some(role)) => {
                return Ok(Self::Web {
                    endpoint: url(&format!("https://sts.{region}.amazonaws.com"))?,
                    file: file.into(),
                    role,
                    session: setting("AWS_ROLE_SESSION_NAME")?
                        .unwrap_or_else(|| "MatrixDocumentSource".into()),
                })
            }
            (None, None) => (),
            _ => return Err(DocError::Invalid),
        }
        if let Some(relative) = setting("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")? {
            if !relative.starts_with('/')
                || relative.starts_with("//")
                || relative.contains('\\')
                || relative.bytes().any(|byte| byte.is_ascii_control())
            {
                return Err(DocError::Invalid);
            }
            return Ok(Self::Container {
                endpoint: endpoint_url(&format!("http://169.254.170.2{relative}"))?,
                authorization: None,
            });
        }
        if let Some(full) = setting("AWS_CONTAINER_CREDENTIALS_FULL_URI")? {
            let endpoint = endpoint_url(&full)?;
            if !crate::wire::aws_container_host(&endpoint) {
                return Err(DocError::OutOfScope);
            }
            let authorization =
                if let Some(file) = setting("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE")? {
                    Some(Secret::File(file.into()))
                } else {
                    setting("AWS_CONTAINER_AUTHORIZATION_TOKEN")?
                        .map(|_| Secret::Env("AWS_CONTAINER_AUTHORIZATION_TOKEN"))
                };
            return Ok(Self::Container {
                endpoint,
                authorization,
            });
        }
        if setting("AWS_EC2_METADATA_DISABLED")?
            .is_some_and(|disabled| disabled.eq_ignore_ascii_case("true"))
        {
            return Err(DocError::Denied);
        }
        let endpoint = match setting("AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE")?
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("ipv4") => "http://169.254.169.254",
            Some("ipv6") => "http://[fd00:ec2::254]",
            _ => return Err(DocError::Invalid),
        };
        Ok(Self::ImdsV2(url(endpoint)?))
    }

    pub(crate) fn route(&self) -> AuthRoute {
        match self {
            Self::Web { endpoint, .. } => AuthRoute::AwsSts(endpoint.clone()),
            Self::Container { endpoint, .. } => AuthRoute::AwsContainer(endpoint.clone()),
            Self::ImdsV2(endpoint) => AuthRoute::AwsImds(endpoint.clone()),
        }
    }

    pub(crate) fn configure(&self, builder: AmazonS3Builder, wire: Wire) -> AmazonS3Builder {
        let builder = builder.with_http_connector(wire.clone());
        match self {
            // The SDK's IMDS provider performs the session PUT and role GETs,
            // with IMDSv1 fallback disabled by default.
            Self::ImdsV2(endpoint) => {
                builder.with_metadata_endpoint(endpoint.as_str().trim_end_matches('/'))
            }
            _ => builder.with_credentials(Credentials::new(wire, self.clone())),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsResult {
    assume_role_with_web_identity_result: StsCredentials,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StsCredentials {
    credentials: AwsToken,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AwsToken {
    access_key_id: String,
    secret_access_key: String,
    #[serde(alias = "Token")]
    session_token: String,
    expiration: Option<DateTime<Utc>>,
}

#[async_trait]
impl RefreshCredential for AwsIdentity {
    type Credential = AwsCredential;

    async fn refresh(&self, wire: &Wire) -> TokenResult<Self::Credential> {
        let token = match self {
            Self::Web {
                endpoint,
                file,
                role,
                session,
            } => {
                wire.check_auth(endpoint)?;
                let token = secret_file(file).await?;
                let request = post_form(
                    endpoint,
                    &[
                        ("Action", "AssumeRoleWithWebIdentity"),
                        ("Version", "2011-06-15"),
                        ("RoleArn", role),
                        ("RoleSessionName", session),
                        ("WebIdentityToken", token.trim()),
                    ],
                )?;
                let body = auth_response(wire, request).await?;
                let result: StsResult =
                    quick_xml::de::from_reader(body.as_slice()).map_err(|_| DocError::Invalid)?;
                result.assume_role_with_web_identity_result.credentials
            }
            Self::Container {
                endpoint,
                authorization,
            } => {
                wire.check_auth(endpoint)?;
                let mut request = http::Request::get(endpoint.as_str());
                if let Some(authorization) = authorization {
                    request = request
                        .header(header::AUTHORIZATION, authorization.resolve().await?.trim());
                }
                let request = request
                    .body(HttpRequestBody::empty())
                    .map_err(|_| DocError::Invalid)?;
                let body = auth_response(wire, request).await?;
                serde_json::from_slice(&body).map_err(|_| DocError::Invalid)?
            }
            Self::ImdsV2(_) => return Err(DocError::Invalid.into()),
        };
        if ![
            &token.access_key_id,
            &token.secret_access_key,
            &token.session_token,
        ]
        .into_iter()
        .all(|value| visible_ascii(value))
        {
            return Err(DocError::Denied.into());
        }
        Ok((
            token
                .expiration
                .map(expires_at)
                .transpose()?
                .unwrap_or_else(Instant::now),
            AwsCredential {
                key_id: token.access_key_id,
                secret_key: token.secret_access_key,
                token: Some(token.session_token),
            },
        ))
    }
}
