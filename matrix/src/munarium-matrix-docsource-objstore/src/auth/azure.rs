// SPDX-License-Identifier: Apache-2.0

use object_store::azure::AzureCredential;

use super::*;

const STORAGE_RESOURCE: &str = "https://storage.azure.com/";
const STORAGE_SCOPE: &str = "https://storage.azure.com/.default";
const VM_IMDS: &str = "http://169.254.169.254/metadata/identity/oauth2/token";
const MSI_API_VERSION: &str = "2019-08-01";

#[derive(Clone)]
pub(crate) enum AzureToken {
    Managed {
        endpoint: Url,
        client_id: Option<String>,
        identity_header: Option<Secret>,
    },
    Federated {
        endpoint: Url,
        client_id: String,
        token_file: PathBuf,
    },
}

impl AzureToken {
    pub(crate) fn from_env() -> Result<Self> {
        Self::from_settings(env)
    }

    pub(crate) fn from_settings(setting: impl Fn(&str) -> Result<Option<String>>) -> Result<Self> {
        let client_id = setting("AZURE_CLIENT_ID")?;
        if let Some(file) = setting("AZURE_FEDERATED_TOKEN_FILE")? {
            let client_id = client_id.ok_or(DocError::Invalid)?;
            let tenant = setting("AZURE_TENANT_ID")?.ok_or(DocError::Invalid)?;
            if !tenant
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
                || matches!(tenant.as_str(), "." | "..")
            {
                return Err(DocError::Invalid);
            }
            let authority = setting("AZURE_AUTHORITY_HOST")?
                .unwrap_or_else(|| "https://login.microsoftonline.com".into());
            let authority = url(&authority)?;
            if authority.scheme() != "https" || authority.path() != "/" {
                return Err(DocError::Invalid);
            }
            let endpoint = authority
                .join(&format!("{tenant}/oauth2/v2.0/token"))
                .map_err(|_| DocError::Invalid)?;
            return Ok(Self::Federated {
                endpoint,
                client_id,
                token_file: file.into(),
            });
        }
        let (endpoint, identity_header) = if let Some(endpoint) = setting("IDENTITY_ENDPOINT")? {
            (
                endpoint_url(&endpoint)?,
                Some(Secret::Env("IDENTITY_HEADER")),
            )
        } else {
            (url(VM_IMDS)?, None)
        };
        Ok(Self::Managed {
            endpoint,
            client_id,
            identity_header,
        })
    }

    pub(crate) fn route(&self) -> AuthRoute {
        match self {
            Self::Managed {
                endpoint,
                identity_header: None,
                ..
            } => AuthRoute::AzureImds(endpoint.clone()),
            Self::Managed { endpoint, .. } => AuthRoute::Get(endpoint.clone()),
            Self::Federated { endpoint, .. } => AuthRoute::Post(endpoint.clone()),
        }
    }
}

#[derive(Deserialize)]
struct ManagedBearer {
    #[serde(flatten)]
    token: Bearer,
    expires_on: Option<UnixTime>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum UnixTime {
    Number(i64),
    String(String),
}

#[async_trait]
impl RefreshCredential for AzureToken {
    type Credential = AzureCredential;

    async fn refresh(&self, wire: &Wire) -> TokenResult<Self::Credential> {
        let (expiry, token) = match self {
            Self::Managed {
                endpoint,
                client_id,
                identity_header,
            } => {
                wire.check_auth(endpoint)?;
                let mut endpoint = endpoint.clone();
                {
                    let mut query = endpoint.query_pairs_mut();
                    query
                        .append_pair("resource", STORAGE_RESOURCE)
                        .append_pair("api-version", MSI_API_VERSION);
                    if let Some(client_id) = client_id {
                        query.append_pair("client_id", client_id);
                    }
                }
                let mut request = http::Request::get(endpoint.as_str());
                if let Some(identity_header) = identity_header {
                    request = request
                        .header("X-IDENTITY-HEADER", identity_header.resolve().await?.trim());
                } else {
                    request = request.header("Metadata", "true");
                }
                let request = request
                    .body(HttpRequestBody::empty())
                    .map_err(|_| DocError::Invalid)?;
                let body = auth_response(wire, request).await?;
                let token: ManagedBearer =
                    serde_json::from_slice(&body).map_err(|_| DocError::Invalid)?;
                let expiry = match token.expires_on {
                    Some(UnixTime::Number(seconds)) => unix_expiry(seconds)?,
                    Some(UnixTime::String(seconds)) => {
                        unix_expiry(seconds.parse().map_err(|_| DocError::Invalid)?)?
                    }
                    None => Instant::now(),
                };
                (expiry, token.token)
            }
            Self::Federated {
                endpoint,
                client_id,
                token_file,
            } => {
                wire.check_auth(endpoint)?;
                let token = secret_file(token_file).await?;
                let request = post_form(
                    endpoint,
                    &[
                        ("grant_type", "client_credentials"),
                        ("scope", STORAGE_SCOPE),
                        ("client_id", client_id),
                        (
                            "client_assertion_type",
                            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                        ),
                        ("client_assertion", token.trim()),
                    ],
                )?;
                let body = auth_response(wire, request).await?;
                let token: TimedBearer =
                    serde_json::from_slice(&body).map_err(|_| DocError::Invalid)?;
                (ttl(token.expires_in.map(Duration::from_secs))?, token.token)
            }
        };
        Ok((
            expiry,
            AzureCredential::BearerToken(token.into_access_token()?),
        ))
    }
}

fn unix_expiry(seconds: i64) -> Result<Instant> {
    let moment = DateTime::from_timestamp_secs(seconds).ok_or(DocError::Invalid)?;
    expires_at(moment)
}
