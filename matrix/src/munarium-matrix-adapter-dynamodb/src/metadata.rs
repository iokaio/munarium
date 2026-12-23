// SPDX-License-Identifier: Apache-2.0
use crate::transport::{
    check_endpoint_host, credential_error, credential_response, usable_cached, Credentials,
    SessionCredentials,
};
use munarium_matrix_adapter::Result;
use munarium_matrix_core::Refusal;
use munarium_matrix_types::assets::EgressSpec;
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    Client, RequestBuilder, Url,
};
use serde::Deserialize;
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::Mutex};

const ECS_HOST: &str = "169.254.170.2";
const IMDS_HOST: &str = "169.254.169.254";
const IMDS_IPV6: &str = "[fd00:ec2::254]";
const IMDS_TOKEN: &str = "x-aws-ec2-metadata-token";
const IMDS_TOKEN_TTL: &str = "x-aws-ec2-metadata-token-ttl-seconds";
const IMDS_ROLE_PATH: &str = "/latest/meta-data/iam/security-credentials/";
const MAX_TOKEN_BYTES: usize = 64 * 1024;

enum Authorization {
    File(PathBuf),
    Inline(String),
    None,
}

enum Source {
    Container(Authorization),
    Imds,
}

pub(crate) struct MetadataProvider {
    url: Url,
    source: Source,
    cache: Mutex<Option<SessionCredentials>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MetadataResponse {
    code: Option<String>,
    #[serde(flatten)]
    credentials: SessionCredentials,
}

impl MetadataProvider {
    pub(crate) fn ecs_url(relative: &str) -> Result<String> {
        if !relative.starts_with('/') || relative.starts_with("//") || relative.contains('\\') {
            return Err(credential_error());
        }
        Ok(format!("http://{ECS_HOST}{relative}"))
    }

    pub(crate) fn container(
        raw: &str,
        egress: &EgressSpec,
        file: Option<PathBuf>,
        token: Option<String>,
    ) -> Result<Self> {
        let url = Url::parse(raw).map_err(|_| credential_error())?;
        let host = check_endpoint_host(&url, egress)?;
        let local = matches!(host, ECS_HOST | "169.254.170.23" | "[fd00:ec2::23]")
            || loopback(host, egress);
        if url.scheme() != "https" && !(url.scheme() == "http" && local) {
            return Err(Refusal::policy_denied(
                "container credentials require HTTPS or a local AWS credential endpoint",
            ));
        }
        let authorization = match (file, token) {
            (Some(file), _) => Authorization::File(file),
            (None, Some(token)) => Authorization::Inline(token),
            (None, None) => Authorization::None,
        };
        Ok(Self::new(url, Source::Container(authorization)))
    }

    pub(crate) fn imds(
        egress: &EgressSpec,
        endpoint: Option<&str>,
        mode: Option<&str>,
    ) -> Result<Self> {
        let url = match endpoint {
            Some(endpoint) => Url::parse(endpoint),
            None => {
                let host = match mode {
                    None => IMDS_HOST,
                    Some(mode) if mode.eq_ignore_ascii_case("IPv4") => IMDS_HOST,
                    Some(mode) if mode.eq_ignore_ascii_case("IPv6") => IMDS_IPV6,
                    Some(_) => return Err(credential_error()),
                };
                Url::parse(&format!("http://{host}/"))
            }
        }
        .map_err(|_| credential_error())?;
        let host = check_endpoint_host(&url, egress)?;
        if url.path() != "/"
            || url.query().is_some()
            || (url.scheme() != "https"
                && !(url.scheme() == "http"
                    && (matches!(host, IMDS_HOST | IMDS_IPV6) || loopback(host, egress))))
        {
            return Err(Refusal::policy_denied(
                "IMDS requires an allowed HTTPS, loopback, or AWS metadata endpoint",
            ));
        }
        Ok(Self::new(url, Source::Imds))
    }

    fn new(url: Url, source: Source) -> Self {
        Self {
            url,
            source,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn principal(&self) -> &'static str {
        match self.source {
            Source::Container(_) => "aws-container-role",
            Source::Imds => "aws-imdsv2-role",
        }
    }

    pub(crate) async fn credentials(
        &self,
        client: &Client,
        rejected: Option<&Credentials>,
    ) -> Result<Credentials> {
        let mut cache = self.cache.lock().await;
        if let Some(credentials) = usable_cached(cache.as_ref(), rejected)? {
            return Ok(credentials);
        }
        let fresh = match &self.source {
            Source::Container(auth) => self.container_credentials(client, auth).await?,
            Source::Imds => self.imds_credentials(client).await?,
        };
        let credentials = fresh.credentials()?;
        *cache = Some(fresh);
        Ok(credentials)
    }

    async fn container_credentials(
        &self,
        client: &Client,
        authorization: &Authorization,
    ) -> Result<SessionCredentials> {
        let request = client.get(self.url.clone());
        let request = match authorization {
            Authorization::File(path) => {
                request.header(AUTHORIZATION, sensitive(&read_token_file(path).await?)?)
            }
            Authorization::Inline(token) => request.header(AUTHORIZATION, sensitive(token)?),
            Authorization::None => request,
        };
        decode_metadata(request, false).await
    }

    async fn imds_credentials(&self, client: &Client) -> Result<SessionCredentials> {
        let url = |path| self.url.join(path).map_err(|_| credential_error());
        let token = metadata_bytes(
            client
                .put(url("/latest/api/token")?)
                .header(IMDS_TOKEN_TTL, "60"),
            MAX_TOKEN_BYTES,
        )
        .await?;
        let token = std::str::from_utf8(&token).map_err(|_| credential_error())?;
        let token = sensitive(token.trim())?;
        let role = metadata_bytes(
            client
                .get(url(IMDS_ROLE_PATH)?)
                .header(IMDS_TOKEN, token.clone()),
            1024,
        )
        .await?;
        let role = std::str::from_utf8(&role)
            .map_err(|_| credential_error())?
            .trim();
        if role.is_empty()
            || matches!(role, "." | "..")
            || !role
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_+=,.@-".contains(&b))
        {
            return Err(credential_error());
        }
        decode_metadata(
            client
                .get(url(&format!("{IMDS_ROLE_PATH}{role}"))?)
                .header(IMDS_TOKEN, token),
            true,
        )
        .await
    }
}

fn loopback(host: &str, egress: &EgressSpec) -> bool {
    (host == "localhost" && egress.allow_private_ranges)
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

async fn decode_metadata(
    request: RequestBuilder,
    require_success_code: bool,
) -> Result<SessionCredentials> {
    let bytes = metadata_bytes(request, 128 * 1024).await?;
    let response: MetadataResponse =
        serde_json::from_slice(&bytes).map_err(|_| credential_error())?;
    match response.code.as_deref() {
        Some("Success") => Ok(response.credentials),
        None if !require_success_code => Ok(response.credentials),
        _ => Err(credential_error()),
    }
}

async fn metadata_bytes(request: RequestBuilder, limit: usize) -> Result<Vec<u8>> {
    credential_response(request.timeout(Duration::from_secs(2)), limit, false)
        .await?
        .ok_or_else(credential_error)
}

fn sensitive(value: &str) -> Result<HeaderValue> {
    if value.trim().is_empty() || value.len() > MAX_TOKEN_BYTES {
        return Err(credential_error());
    }
    let mut value = HeaderValue::from_str(value).map_err(|_| credential_error())?;
    value.set_sensitive(true);
    Ok(value)
}

pub(crate) async fn read_token_file(path: &Path) -> Result<String> {
    if !tokio::fs::metadata(path)
        .await
        .map_err(|_| credential_error())?
        .is_file()
    {
        return Err(credential_error());
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| credential_error())?;
    let mut value = String::new();
    file.take((MAX_TOKEN_BYTES + 1) as u64)
        .read_to_string(&mut value)
        .await
        .map_err(|_| credential_error())?;
    if value.trim().is_empty() || value.len() > MAX_TOKEN_BYTES {
        return Err(credential_error());
    }
    Ok(value.trim().into())
}

#[cfg(test)]
mod tests;
