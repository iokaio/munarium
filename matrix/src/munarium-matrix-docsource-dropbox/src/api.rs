// SPDX-License-Identifier: Apache-2.0

use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use munarium_matrix_docsource::{http::EgressPolicy, DocError, Result};
use reqwest::{header::HeaderValue, Client, RequestBuilder, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use tokio::{sync::Mutex, time::Instant};

use crate::{DropboxConfig, DropboxRoot, DropboxSelection};

const METADATA_LIMIT: u64 = 8 * 1024 * 1024;
const RATE_LIMIT_BODY_LIMIT: u64 = 16 * 1024;
const MAX_RETRIES: u32 = 2;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Decode a collection member independently of the surrounding page.
#[derive(Deserialize, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum VendorRecord<T> {
    Item(T),
    Unrecognized(Value),
}

impl<T> VendorRecord<T> {
    pub fn item(self) -> Option<T> {
        match self {
            Self::Item(item) => Some(item),
            Self::Unrecognized(_) => None,
        }
    }
}

pub(crate) struct Endpoints {
    pub rpc: Url,
    pub content: Url,
}

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Account,
    List,
    Continue,
    Metadata,
    FileMembers,
    FileMembersContinue,
    FolderMembers,
    FolderMembersContinue,
    Links,
    Download,
    Export,
}

impl Route {
    fn path(self) -> &'static str {
        match self {
            Self::Account => "/2/users/get_current_account",
            Self::List => "/2/files/list_folder",
            Self::Continue => "/2/files/list_folder/continue",
            Self::Metadata => "/2/files/get_metadata",
            Self::FileMembers => "/2/sharing/list_file_members",
            Self::FileMembersContinue => "/2/sharing/list_file_members/continue",
            Self::FolderMembers => "/2/sharing/list_folder_members",
            Self::FolderMembersContinue => "/2/sharing/list_folder_members/continue",
            Self::Links => "/2/sharing/list_shared_links",
            Self::Download => "/2/files/download",
            Self::Export => "/2/files/export",
        }
    }

    fn is_content(self) -> bool {
        matches!(self, Self::Download | Self::Export)
    }
}

pub(crate) enum ApiError {
    Document(DocError),
    Conflict(Value),
}

impl ApiError {
    pub fn is_conflict(&self, tag: &str, nested: Option<&str>) -> bool {
        let Self::Conflict(error) = self else {
            return false;
        };
        error[".tag"] == tag && nested.is_none_or(|nested| error[tag][".tag"] == nested)
    }
}

impl From<DocError> for ApiError {
    fn from(value: DocError) -> Self {
        Self::Document(value)
    }
}

impl From<ApiError> for DocError {
    fn from(value: ApiError) -> Self {
        match value {
            ApiError::Document(error) => error,
            ApiError::Conflict(_) => Self::Invalid,
        }
    }
}

pub(crate) struct Api {
    client: Client,
    endpoints: Endpoints,
    token_url: Url,
    config: DropboxConfig,
    root_header: HeaderValue,
    pub scopes: Vec<String>,
    token: Mutex<Option<Arc<Token>>>,
}

struct Token {
    authorization: HeaderValue,
    expiry: Instant,
}

#[derive(Deserialize)]
struct OAuthResponse {
    access_token: String,
    expires_in: u64,
    token_type: String,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct Account {
    account_id: String,
    disabled: bool,
    team: Option<Team>,
    team_member_id: Option<String>,
    root_info: AccountRoot,
}

#[derive(Deserialize)]
struct Team {
    id: String,
}

#[derive(Deserialize)]
struct AccountRoot {
    root_namespace_id: String,
    home_namespace_id: String,
}

impl Api {
    pub fn new(config: DropboxConfig, endpoints: Endpoints) -> Result<Self> {
        let egress = EgressPolicy::new(config.allow_hosts.clone());
        let token_url = endpoints
            .rpc
            .join("/oauth2/token")
            .map_err(|_| DocError::Invalid)?;
        // OAuth refresh and the RPCs share the same origin.
        egress.check(&token_url)?;
        egress.check(&endpoints.content)?;
        let mut scopes = vec![
            "account_info.read",
            "files.content.read",
            "files.metadata.read",
            "sharing.read",
        ];
        if config.selection.is_some() {
            scopes.push("team_data.member");
        }
        let root = match &config.root {
            DropboxRoot::Home(id) | DropboxRoot::Namespace(id) => {
                serde_json::json!({".tag": "namespace_id", "namespace_id": id})
            }
            DropboxRoot::Root(id) => serde_json::json!({".tag": "root", "root": id}),
        };
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|_| DocError::Invalid)?;
        Ok(Self {
            client,
            endpoints,
            token_url,
            config,
            root_header: json_header(&root)?,
            scopes: scopes.into_iter().map(str::to_owned).collect(),
            token: Mutex::new(None),
        })
    }

    async fn token(&self, rejected: Option<&Arc<Token>>, deadline: Instant) -> Result<Arc<Token>> {
        let mut slot = self.token.lock().await;
        if let Some(token) = slot.as_ref() {
            if token.expiry > Instant::now() && rejected.is_none_or(|old| !Arc::ptr_eq(old, token))
            {
                return Ok(token.clone());
            }
        }
        let credentials = &self.config.credentials;
        let (key, secret, refresh) = tokio::try_join!(
            credentials.app_key.resolve(),
            credentials.app_secret.resolve(),
            credentials.refresh_token.resolve(),
        )?;
        let scope = self.scopes.join(" ");
        let request = self.client.post(self.token_url.clone()).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &key),
            ("client_secret", &secret),
            ("refresh_token", &refresh),
            ("scope", &scope),
        ]);
        let response = self.send(request, deadline, false).await?;
        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED
        ) {
            return Err(DocError::Denied);
        }
        let received_at = Instant::now();
        let grant: OAuthResponse = json(success(response).await?).await?;
        let mut granted: Vec<_> = grant
            .scope
            .as_deref()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .collect();
        granted.sort_unstable();
        if !grant.token_type.eq_ignore_ascii_case("bearer")
            || granted != self.scopes
            || grant.expires_in == 0
            || grant.access_token.is_empty()
            || grant
                .access_token
                .bytes()
                .any(|byte| byte.is_ascii_whitespace())
        {
            return Err(DocError::Denied);
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", grant.access_token))
            .map_err(|_| DocError::Invalid)?;
        authorization.set_sensitive(true);
        let account: Account = json(
            success(
                self.send(
                    self.request(Route::Account, &Value::Null, &authorization)?,
                    deadline,
                    false,
                )
                .await?,
            )
            .await?,
        )
        .await?;
        if account.disabled {
            return Err(DocError::Denied);
        }
        if account.account_id != self.config.account_id
            || account.team.as_ref().map(|team| team.id.as_str()) != self.config.team_id.as_deref()
            || self.config.selection.as_ref().is_some_and(|selection| {
                Some(selection.member_id()) != account.team_member_id.as_deref()
            })
            || match &self.config.root {
                DropboxRoot::Home(id) => *id != account.root_info.home_namespace_id,
                DropboxRoot::Root(id) => *id != account.root_info.root_namespace_id,
                DropboxRoot::Namespace(_) => false,
            }
        {
            return Err(DocError::OutOfScope);
        }
        let expiry = received_at
            .checked_add(Duration::from_secs(grant.expires_in))
            .filter(|expiry| *expiry > Instant::now())
            .ok_or(DocError::Denied)?;
        let token = Arc::new(Token {
            authorization,
            expiry: expiry - Duration::from_secs(30.min(grant.expires_in / 2)),
        });
        *slot = Some(token.clone());
        Ok(token)
    }

    fn request(&self, route: Route, args: &Value, auth: &HeaderValue) -> Result<RequestBuilder> {
        let host = if route.is_content() {
            &self.endpoints.content
        } else {
            &self.endpoints.rpc
        };
        let url = host.join(route.path()).map_err(|_| DocError::Invalid)?;
        let mut request = self
            .client
            .post(url)
            .header(reqwest::header::AUTHORIZATION, auth.clone());
        if let Some(selection) = &self.config.selection {
            let header = match selection {
                DropboxSelection::User(_) => "dropbox-api-select-user",
                DropboxSelection::Admin(_) => "dropbox-api-select-admin",
            };
            request = request.header(header, selection.member_id());
        }
        if matches!(route, Route::Account) {
            return Ok(request);
        }
        request = request.header("dropbox-api-path-root", self.root_header.clone());
        if route.is_content() {
            Ok(request.header("dropbox-api-arg", json_header(args)?))
        } else {
            Ok(request.json(args))
        }
    }

    pub async fn rpc<T: DeserializeOwned>(
        &self,
        route: Route,
        args: Value,
        deadline: Instant,
    ) -> std::result::Result<T, ApiError> {
        json(self.call(route, args, deadline).await?)
            .await
            .map_err(Into::into)
    }

    pub async fn call(
        &self,
        route: Route,
        args: Value,
        deadline: Instant,
    ) -> std::result::Result<Response, ApiError> {
        let mut token = self.token(None, deadline).await?;
        let mut response = self
            .send(
                self.request(route, &args, &token.authorization)?,
                deadline,
                true,
            )
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            token = self.token(Some(&token), deadline).await?;
            response = self
                .send(
                    self.request(route, &args, &token.authorization)?,
                    deadline,
                    true,
                )
                .await?;
        }
        success(response).await
    }

    async fn send(
        &self,
        request: RequestBuilder,
        deadline: Instant,
        source: bool,
    ) -> Result<Response> {
        let mut attempt = 0;
        loop {
            let response = request
                .try_clone()
                .ok_or(DocError::Invalid)?
                .timeout(deadline.saturating_duration_since(Instant::now()))
                .send()
                .await
                .map_err(|_| DocError::Unavailable)?;
            let status = response.status();
            if !matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            ) {
                return Ok(response);
            }
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(parse_retry_after);
            let retry_after = if status == StatusCode::TOO_MANY_REQUESTS && retry_after.is_none() {
                let body = read_bytes(response, RATE_LIMIT_BODY_LIMIT).await;
                body.ok().as_deref().and_then(rate_limit_delay)
            } else {
                drop(response);
                retry_after
            };
            munarium_matrix_docsource::record_http_status(source, status.as_u16());
            let delay = retry_after
                .filter(|delay| !delay.is_zero())
                .unwrap_or_else(|| {
                    let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]) % 125;
                    Duration::from_millis((250 << attempt) + jitter)
                });
            if attempt == MAX_RETRIES
                || delay > MAX_RETRY_AFTER
                || delay >= deadline.saturating_duration_since(Instant::now())
            {
                return Err(
                    if status == StatusCode::TOO_MANY_REQUESTS || retry_after.is_some() {
                        DocError::Throttled {
                            retry_after: delay.clamp(Duration::from_secs(1), MAX_RETRY_AFTER),
                        }
                    } else {
                        DocError::Unavailable
                    },
                );
            }
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }
}

fn parse_retry_after(header: &HeaderValue) -> Option<Duration> {
    let value = header.to_str().ok()?.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(
            value
                .parse()
                .map(Duration::from_secs)
                .unwrap_or(Duration::MAX),
        );
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(SystemTime::now()).unwrap_or_default())
}

fn rate_limit_delay(body: &[u8]) -> Option<Duration> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let error = &body["error"];
    match error["reason"][".tag"].as_str()? {
        "too_many_requests" | "too_many_write_operations" => match error.get("retry_after") {
            Some(seconds) => seconds.as_u64().map(Duration::from_secs),
            None => Some(Duration::from_secs(1)),
        },
        _ => None,
    }
}

async fn success(response: Response) -> std::result::Result<Response, ApiError> {
    match response.status() {
        StatusCode::OK => Ok(response),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(DocError::Denied.into()),
        StatusCode::UNPROCESSABLE_ENTITY => Err(DocError::OutOfScope.into()),
        StatusCode::CONFLICT => {
            #[derive(Deserialize)]
            struct ErrorBody {
                error: Value,
            }
            let body: ErrorBody = json(response).await?;
            Err(ApiError::Conflict(body.error))
        }
        status if status.is_server_error() => Err(DocError::Unavailable.into()),
        _ => Err(DocError::Invalid.into()),
    }
}

fn json_header(value: &Value) -> Result<HeaderValue> {
    let mut ascii = String::new();
    for unit in value.to_string().encode_utf16() {
        if unit < 0x7f {
            ascii.push(char::from_u32(u32::from(unit)).ok_or(DocError::Invalid)?);
        } else {
            use std::fmt::Write;
            write!(ascii, "\\u{unit:04x}").map_err(|_| DocError::Invalid)?;
        }
    }
    let mut header = HeaderValue::from_str(&ascii).map_err(|_| DocError::Invalid)?;
    header.set_sensitive(true);
    Ok(header)
}

async fn json<T: DeserializeOwned>(response: Response) -> Result<T> {
    serde_json::from_slice(&read_bytes(response, METADATA_LIMIT).await?)
        .map_err(|_| DocError::Invalid)
}

pub(crate) fn result_header<T: DeserializeOwned>(response: &Response) -> Result<T> {
    let header = response
        .headers()
        .get("dropbox-api-result")
        .ok_or(DocError::Invalid)?;
    serde_json::from_slice(header.as_bytes()).map_err(|_| DocError::Invalid)
}

pub(crate) async fn read_bytes(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|size| size > limit) {
        return Err(DocError::TooLarge);
    }
    let mut result = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DocError::Unavailable)? {
        if (result.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(DocError::TooLarge);
        }
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}
