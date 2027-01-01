// SPDX-License-Identifier: Apache-2.0

use std::{
    future::Future,
    net::Ipv4Addr,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use munarium_matrix_docsource::{http::EgressPolicy, DocError, DocSkip, Result};
use object_store::{
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpService,
    },
    ClientOptions,
};
use quick_xml::{events::Event, Reader};
use reqwest::{header, Method, StatusCode, Url};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use tokio::time::Instant;

use crate::{etag, logical_path, Kind};

const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_AUTH_BYTES: usize = 64 * 1024;
const MAX_RETRIES: u32 = 2;
const IMDS_RETRIES: u32 = 5;
const IMDS_MAX_BACKOFF: Duration = Duration::from_secs(32);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);
pub(crate) const GCS_GENERATION_MATCH: &str = "x-goog-if-generation-match";

tokio::task_local! {
    static DEADLINE: Instant;
}

pub(crate) async fn within_timeout<T>(
    timeout: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(DocError::Invalid)?;
    DEADLINE
        .scope(deadline, tokio::time::timeout_at(deadline, work))
        .await
        .map_err(|_| DocError::Unavailable)?
}

#[derive(Clone)]
pub(crate) struct ListRequest(pub String);

/// Metadata already known for the version constrained by If-Match.
#[derive(Clone, Copy)]
pub(crate) struct PinnedMeta {
    pub size: Option<u64>,
    pub modified: Option<DateTime<Utc>>,
    pub generation: Option<u64>,
}

/// Preserve key spelling before object_store normalizes leading/trailing slashes.
#[derive(Clone)]
pub(crate) struct ListedPage {
    pub items: Vec<ListedObject>,
    pub skipped: Vec<DocSkip>,
}

#[derive(Clone)]
pub(crate) struct ListedObject {
    pub key: String,
    pub size: Option<u64>,
    pub modified: Option<DateTime<Utc>>,
    pub etag: Option<String>,
    pub generation: Option<u64>,
    pub media: Option<String>,
    pub encoding: Option<String>,
}

#[derive(Clone)]
pub(crate) enum AuthRoute {
    #[cfg(test)]
    None,
    Get(Url),
    Post(Url),
    AzureImds(Url),
    AwsContainer(Url),
    AwsImds(Url),
    AwsSts(Url),
}

impl AuthRoute {
    fn permits(&self, method: &Method, url: &Url) -> bool {
        let endpoint = match self {
            Self::Get(endpoint) | Self::AzureImds(endpoint) if *method == Method::GET => endpoint,
            Self::Post(endpoint) | Self::AwsSts(endpoint) if *method == Method::POST => endpoint,
            Self::AwsContainer(endpoint) if *method == Method::GET => {
                return endpoint == url && aws_container_host(url);
            }
            Self::AwsImds(endpoint)
                if (*method == Method::PUT && url.path() == "/latest/api/token")
                    || (*method == Method::GET && imds_role_path(url.path())) =>
            {
                return url.origin() == endpoint.origin() && url.query().is_none();
            }
            _ => return false,
        };
        url.origin() == endpoint.origin() && url.path() == endpoint.path()
    }
}

fn imds_role_path(path: &str) -> bool {
    path.strip_prefix("/latest/meta-data/iam/security-credentials/")
        .is_some_and(|role| {
            role != "."
                && role != ".."
                && role
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_+=,.@-".contains(&byte))
        })
}

pub(crate) fn aws_container_host(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    matches!(
        host,
        "localhost" | "[::1]" | "169.254.170.2" | "169.254.170.23" | "[fd00:ec2::23]"
    ) || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

#[derive(Clone)]
pub(crate) struct Wire {
    kind: Kind,
    data: Url,
    data_path: String,
    auth: AuthRoute,
    egress: EgressPolicy,
    allow_hosts: Vec<String>,
    client: reqwest::Client,
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wire").finish_non_exhaustive()
    }
}

impl Wire {
    pub(crate) fn new(
        kind: Kind,
        data: Url,
        auth: AuthRoute,
        allow_hosts: Vec<String>,
    ) -> Result<Self> {
        // The workspace also installs ring in the binary. Allow standalone
        // callers such as the conformance and emulator tests.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| DocError::Invalid)?;
        // GCS's XML transport percent-encodes all non-alphanumeric bytes,
        // including hyphens in the bucket segment.
        let data_path = if kind == Kind::Gcs {
            use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
            format!(
                "/{}",
                utf8_percent_encode(data.path().trim_matches('/'), NON_ALPHANUMERIC)
            )
        } else {
            data.path().trim_end_matches('/').to_owned()
        };
        Ok(Self {
            kind,
            data,
            data_path,
            auth,
            egress: EgressPolicy::new(allow_hosts.clone()),
            allow_hosts,
            client,
        })
    }

    pub(crate) fn check_data(&self) -> Result<()> {
        self.egress.check(&self.data)
    }

    pub(crate) fn check_auth(&self, url: &Url) -> Result<()> {
        if url.username().is_empty()
            && url.password().is_none()
            && (self.egress.check(url).is_ok() || self.permits_local_auth(url))
        {
            Ok(())
        } else {
            Err(DocError::OutOfScope)
        }
    }

    fn permits_local_auth(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
        let local_identity = match &self.auth {
            AuthRoute::AwsContainer(_) => aws_container_host(url),
            AuthRoute::AwsImds(_) => matches!(host, "169.254.169.254" | "fd00:ec2::254"),
            _ => {
                host.parse::<Ipv4Addr>()
                    .is_ok_and(|address| address.is_link_local())
                    || matches!(host, "metadata.google.internal" | "localhost")
            }
        };
        url.scheme() == "http"
            && local_identity
            && self
                .allow_hosts
                .iter()
                .any(|allowed| allowed.trim_matches(['[', ']']).eq_ignore_ascii_case(host))
    }
}

impl HttpConnector for Wire {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.clone()))
    }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub(crate) enum Failure {
    #[error("the document source credential was rejected")]
    Unauthorized,
    #[error("the document source returned an ambiguous bad request")]
    RefreshThenInvalid,
    #[error("the document or its store was not found")]
    Missing,
    #[error(transparent)]
    Document(#[from] DocError),
}

impl Failure {
    pub(crate) fn from_store(error: object_store::Error) -> Self {
        Self::find(&error).unwrap_or_else(|| match error {
            object_store::Error::InvalidPath { .. } => DocError::Invalid.into(),
            _ => DocError::Unavailable.into(),
        })
    }

    pub(crate) fn from_http(error: HttpError) -> Self {
        Self::find(&error).unwrap_or_else(|| DocError::Unavailable.into())
    }

    fn find(mut source: &(dyn std::error::Error + 'static)) -> Option<Self> {
        loop {
            if let Some(failure) = source.downcast_ref::<Self>() {
                return Some(*failure);
            }
            source = source.source()?;
        }
    }

    pub(crate) fn document(self) -> DocError {
        match self {
            Self::Unauthorized => DocError::Denied,
            Self::RefreshThenInvalid => DocError::Invalid,
            Self::Missing => DocError::VersionChanged,
            Self::Document(error) => error,
        }
    }

    fn http(self) -> HttpError {
        HttpError::new(HttpErrorKind::Decode, self)
    }
}

#[async_trait]
impl HttpService for Wire {
    async fn call(&self, request: HttpRequest) -> std::result::Result<HttpResponse, HttpError> {
        self.send(request).await.map_err(Failure::http)
    }
}

impl Wire {
    async fn send(&self, request: HttpRequest) -> std::result::Result<HttpResponse, Failure> {
        let (parts, body) = request.into_parts();
        let url = Url::parse(&parts.uri.to_string()).map_err(|_| DocError::OutOfScope)?;
        let listing = parts.extensions.get::<ListRequest>();
        let pinned = parts.extensions.get::<PinnedMeta>();
        let data = url.origin() == self.data.origin()
            && matches!(parts.method, Method::GET | Method::HEAD)
            && (url.path().trim_end_matches('/') == self.data_path
                || url
                    .path()
                    .strip_prefix(&self.data_path)
                    .is_some_and(|tail| tail.starts_with('/')));
        let auth = !data && self.auth.permits(&parts.method, &url);
        if !(data && self.egress.check(&url).is_ok() || auth && self.check_auth(&url).is_ok()) {
            return Err(DocError::OutOfScope.into());
        }
        let mut headers = parts.headers;
        for (_, value) in &mut headers {
            value.set_sensitive(true);
        }
        if data && listing.is_none() && self.kind == Kind::Gcs {
            // Prevent Cloud Storage from transcoding stored gzip bytes.
            headers.insert(
                header::ACCEPT_ENCODING,
                header::HeaderValue::from_static("gzip"),
            );
        }
        if let Some(generation) = pinned.and_then(|meta| meta.generation) {
            headers.insert(GCS_GENERATION_MATCH, header::HeaderValue::from(generation));
        }
        let payload = body.as_bytes().cloned().ok_or(DocError::Invalid)?;
        let validated = self
            .client
            .request(parts.method, url)
            .headers(headers)
            .body(payload)
            .build()
            .map_err(|_| DocError::Invalid)?;
        let response = self.respond(&validated, data, listing.is_some()).await?;
        if listing.is_some() || auth {
            let mut headers = response.headers().clone();
            let mut bytes = limited(
                response,
                if listing.is_some() {
                    MAX_LIST_BYTES
                } else {
                    MAX_AUTH_BYTES
                },
            )
            .await?;
            let names = listing
                .map(|list| check_listing(self.kind, &mut bytes, &list.0))
                .transpose()?;
            if names.is_some() {
                headers.insert(
                    header::CONTENT_LENGTH,
                    header::HeaderValue::from(bytes.len()),
                );
            }
            let mut response = HttpResponse::new(bytes.into());
            *response.headers_mut() = headers;
            if let Some(names) = names {
                response.extensions_mut().insert(names);
            }
            return Ok(response);
        }
        let mut response: http::Response<reqwest::Body> = response.into();
        if let Some(meta) = pinned {
            // A successful conditional response proves the requested version.
            // Supply already-known metadata if the SDK expects an absent
            // header. A returned header is kept for the connector to verify.
            let headers = response.headers_mut();
            if let Some(generation) = meta.generation {
                let served = headers
                    .get("x-goog-generation")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok());
                if served != Some(generation) {
                    return Err(DocError::VersionChanged.into());
                }
                // The SDK parser requires an ETag. GCS pinning uses the
                // verified generation, even when an ETag is absent.
                headers
                    .entry(header::ETAG)
                    .or_insert_with(|| header::HeaderValue::from(generation));
            } else if let Some(condition) = validated.headers().get(header::IF_MATCH) {
                headers
                    .entry(header::ETAG)
                    .or_insert_with(|| condition.clone());
            }
            if let Some(size) = meta.size {
                headers
                    .entry(header::CONTENT_LENGTH)
                    .or_insert_with(|| header::HeaderValue::from(size));
            }
            if validated.method() == Method::HEAD
                && (meta.size.is_none() && !headers.contains_key(header::CONTENT_LENGTH)
                    || meta.modified.is_none() && !headers.contains_key(header::LAST_MODIFIED))
            {
                return Err(DocError::VersionChanged.into());
            }
            if let Some(modified) = meta
                .modified
                .filter(|_| !headers.contains_key(header::LAST_MODIFIED))
            {
                let modified = modified.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
                headers.insert(
                    header::LAST_MODIFIED,
                    modified.parse().map_err(|_| DocError::Invalid)?,
                );
            }
        }
        let (parts, body) = response.into_parts();
        Ok(HttpResponse::from_parts(
            parts,
            object_store::client::HttpResponseBody::new(
                body.map_err(|_| Failure::from(DocError::Unavailable).http()),
            ),
        ))
    }

    async fn respond(
        &self,
        request: &reqwest::Request,
        data: bool,
        list: bool,
    ) -> std::result::Result<reqwest::Response, Failure> {
        let azure_imds = !data && matches!(self.auth, AuthRoute::AzureImds(_));
        let retries = if azure_imds {
            IMDS_RETRIES
        } else {
            MAX_RETRIES
        };
        let method = request.method();
        for attempt in 0..=retries {
            let request = request.try_clone().ok_or(DocError::Invalid)?;
            let (failure, delay) = match self.client.execute(request).await {
                Ok(response) if response.status() == StatusCode::OK => return Ok(response),
                Ok(response) => self.classify(response, method, data, list, attempt).await,
                Err(error) if error.is_connect() || error.is_timeout() || error.is_request() => (
                    DocError::Unavailable.into(),
                    Some(backoff(self.kind, azure_imds, false, attempt)),
                ),
                Err(_) => return Err(DocError::Unavailable.into()),
            };
            if let Some(delay) = delay {
                let fits_deadline = DEADLINE
                    .try_with(|deadline| delay < deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(true);
                if attempt < retries && fits_deadline {
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            return Err(failure);
        }
        Err(DocError::Unavailable.into())
    }

    async fn classify(
        &self,
        response: reqwest::Response,
        method: &Method,
        data: bool,
        list: bool,
        attempt: u32,
    ) -> (Failure, Option<Duration>) {
        let status = response.status();
        let retry = retry_after(response.headers());
        let azure_code = response
            .headers()
            .get("x-ms-error-code")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let aws_sts = !data && matches!(self.auth, AuthRoute::AwsSts(_));
        let aws_head = data && self.kind == Kind::S3 && method == Method::HEAD;
        let azure_imds = !data && matches!(self.auth, AuthRoute::AzureImds(_));
        let should_read = method != Method::HEAD
            && ((data && status == StatusCode::NOT_FOUND)
                || ((data && self.kind == Kind::S3 || aws_sts)
                    && matches!(
                        status,
                        StatusCode::BAD_REQUEST
                            | StatusCode::FORBIDDEN
                            | StatusCode::SERVICE_UNAVAILABLE
                    )));
        let xml_code = if should_read {
            let bytes = limited(response, MAX_AUTH_BYTES).await.unwrap_or_default();
            if aws_sts {
                quick_xml::de::from_reader::<_, StsErrorBody>(bytes.as_slice())
                    .ok()
                    .map(|body| body.error.code)
            } else {
                quick_xml::de::from_reader::<_, ErrorBody>(bytes.as_slice())
                    .ok()
                    .map(|body| body.code)
            }
        } else {
            None
        };
        let code = azure_code.as_deref().or(xml_code.as_deref());
        let throttled = status == StatusCode::TOO_MANY_REQUESTS
            || self.kind == Kind::AzBlob && code == Some("ServerBusy")
            || aws_head && status == StatusCode::SERVICE_UNAVAILABLE
            || matches!(
                code,
                Some("SlowDown" | "Throttling" | "ThrottlingException" | "RequestLimitExceeded")
            );
        let transient = throttled
            || matches!(code, Some("RequestTimeout" | "IDPCommunicationError"))
            || azure_imds && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
            || matches!(
                status,
                StatusCode::REQUEST_TIMEOUT
                    | StatusCode::INTERNAL_SERVER_ERROR
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            )
            || self.kind == Kind::Gcs && status.is_server_error();
        let failure = match status {
            StatusCode::UNAUTHORIZED => Failure::Unauthorized,
            _ if matches!(
                code,
                Some("ExpiredToken" | "InvalidToken" | "TokenRefreshRequired")
            ) =>
            {
                Failure::Unauthorized
            }
            _ if throttled || transient && retry.is_some() => {
                if data && throttled {
                    munarium_matrix_docsource::record_throttle();
                }
                throttle(retry)
            }
            StatusCode::FORBIDDEN => DocError::Denied.into(),
            StatusCode::NOT_FOUND if matches!(code, Some("NoSuchBucket" | "ContainerNotFound")) => {
                DocError::Unavailable.into()
            }
            StatusCode::NOT_FOUND if data && !list && method == Method::HEAD && code.is_none() => {
                Failure::Missing
            }
            StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND if data && !list => {
                DocError::VersionChanged.into()
            }
            StatusCode::BAD_REQUEST if aws_head => Failure::RefreshThenInvalid,
            StatusCode::BAD_REQUEST if !transient => DocError::Invalid.into(),
            _ => DocError::Unavailable.into(),
        };
        let delay = transient.then(|| {
            let schedule = backoff(self.kind, azure_imds, throttled, attempt);
            if azure_imds {
                retry.unwrap_or_default().max(schedule)
            } else {
                retry.unwrap_or(schedule)
            }
        });
        (failure, delay)
    }
}

fn backoff(kind: Kind, azure_imds: bool, throttled: bool, attempt: u32) -> Duration {
    if azure_imds {
        return Duration::from_secs(2_u64.pow(attempt + 1)).min(IMDS_MAX_BACKOFF);
    }
    let base_ms = match kind {
        Kind::S3 if !throttled => 50,
        Kind::AzBlob => 800,
        _ => 1000,
    };
    let ceiling = base_ms * 2_u64.pow(attempt);
    let mut random = [0; 8];
    let delay = if SystemRandom::new().fill(&mut random).is_ok() {
        u64::from_le_bytes(random)
    } else {
        u64::MAX
    };
    if kind == Kind::Gcs {
        Duration::from_millis(ceiling + delay % 1000)
    } else {
        Duration::from_millis(delay % (ceiling + 1))
    }
}

fn throttle(delay: Option<Duration>) -> Failure {
    DocError::Throttled {
        retry_after: delay.unwrap_or(Duration::from_secs(1)),
    }
    .into()
}

fn retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    if let Some(ms) = headers
        .get("x-ms-retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
    {
        return Some(Duration::from_millis(ms).min(MAX_RETRY_AFTER));
    }
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    }
    httpdate::parse_http_date(value).ok().map(|date| {
        date.duration_since(SystemTime::now())
            .unwrap_or_default()
            .min(MAX_RETRY_AFTER)
    })
}

pub(crate) async fn limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(DocError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DocError::Unavailable)? {
        if chunk.len() > limit - bytes.len() {
            return Err(DocError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorBody {
    code: String,
}

#[derive(Deserialize)]
struct StsErrorBody {
    #[serde(rename = "Error")]
    error: ErrorBody,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketList {
    is_truncated: bool,
    next_continuation_token: Option<String>,
    encoding_type: Option<String>,
    key_count: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketObject {
    key: Option<String>,
    size: Option<String>,
    last_modified: Option<String>,
    #[serde(rename = "ETag")]
    e_tag: Option<String>,
    generation: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureList {
    #[serde(rename = "Blobs")]
    _blobs: serde::de::IgnoredAny,
    #[serde(rename = "NextMarker")]
    _next_marker: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureObject {
    name: Option<BlobName>,
    properties: Option<BlobProperties>,
}

#[derive(Deserialize)]
struct BlobName {
    #[serde(rename = "$text")]
    key: Option<String>,
    #[serde(rename = "@Encoded", default)]
    encoded: bool,
}

#[derive(Default, Deserialize)]
struct BlobProperties {
    #[serde(rename = "ResourceType")]
    resource_type: Option<String>,
    #[serde(rename = "Last-Modified")]
    last_modified: Option<String>,
    #[serde(rename = "Content-Length")]
    size: Option<String>,
    #[serde(rename = "Content-Type")]
    content_type: Option<String>,
    #[serde(rename = "Content-Encoding")]
    content_encoding: Option<String>,
    #[serde(rename = "Etag")]
    e_tag: Option<String>,
}

fn check_listing(kind: Kind, bytes: &mut Vec<u8>, prefix: &str) -> Result<ListedPage> {
    let azure = kind == Kind::AzBlob;
    let mut reader = Reader::from_reader(bytes.as_slice());
    reader.config_mut().trim_text(true);
    let (root, element, level): (&[u8], &[u8], _) = if azure {
        (b"EnumerationResults", b"Blob", 2)
    } else {
        (b"ListBucketResult", b"Contents", 1)
    };
    let mut depth = 0_usize;
    let mut opened = false;
    let mut in_blobs = false;
    let mut paths = ListedPage {
        items: Vec::new(),
        skipped: Vec::new(),
    };
    let mut entries = Vec::new();
    let mut key_count = 0;
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|_| DocError::Invalid)?;
        match event {
            Event::Start(tag) if depth == 0 => {
                if opened || tag.local_name().as_ref() != root {
                    return Err(DocError::Invalid);
                }
                opened = true;
                depth += 1;
            }
            Event::Start(ref tag) | Event::Empty(ref tag)
                if depth == level
                    && (!azure || in_blobs)
                    && tag.local_name().as_ref() == element =>
            {
                // Capture the record independently so a malformed optional
                // field cannot prevent the SDK from decoding its neighbors.
                if matches!(event, Event::Start(_)) {
                    reader
                        .read_to_end(tag.name())
                        .map_err(|_| DocError::Invalid)?;
                }
                let end = reader.buffer_position() as usize;
                if let Some(item) =
                    list_entry(kind, &bytes[start..end], prefix, &mut paths.skipped)?
                {
                    paths.items.push(item);
                }
                // Keep the SDK in charge of pagination, and give it only the
                // envelope. Its object decoder requires metadata which some
                // entries omit and which this connector can obtain via HEAD.
                entries.push(start..end);
                key_count += 1;
            }
            Event::Start(ref tag) | Event::Empty(ref tag)
                if !azure && depth == 1 && tag.local_name().as_ref() == b"CommonPrefixes" =>
            {
                return Err(DocError::Invalid);
            }
            Event::Start(tag) => {
                if depth == 1 {
                    in_blobs = tag.local_name().as_ref() == b"Blobs";
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.checked_sub(1).ok_or(DocError::Invalid)?;
                if depth == 1 {
                    in_blobs = false;
                }
            }
            Event::Eof if opened && depth == 0 => break,
            Event::Eof | Event::DocType(_) => return Err(DocError::Invalid),
            Event::Empty(_) if depth == 0 => return Err(DocError::Invalid),
            Event::Text(text) if depth == 0 && !text.is_empty() => return Err(DocError::Invalid),
            _ => (),
        }
    }
    if azure {
        let _: AzureList =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| DocError::Invalid)?;
    } else {
        let list: BucketList =
            quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| DocError::Invalid)?;
        if list.encoding_type.is_some()
            || list.key_count.is_some_and(|count| count != key_count)
            || list.is_truncated
                != list
                    .next_continuation_token
                    .as_ref()
                    .is_some_and(|token| !token.is_empty())
        {
            return Err(DocError::Invalid);
        }
    }
    if !entries.is_empty() {
        let mut filtered = Vec::with_capacity(bytes.len());
        let mut from = 0;
        for range in entries {
            filtered.extend_from_slice(&bytes[from..range.start]);
            from = range.end;
        }
        filtered.extend_from_slice(&bytes[from..]);
        *bytes = filtered;
    }
    Ok(paths)
}

fn list_entry(
    kind: Kind,
    bytes: &[u8],
    prefix: &str,
    skipped: &mut Vec<DocSkip>,
) -> Result<Option<ListedObject>> {
    let item = match read_entry(kind, bytes, prefix) {
        Ok(Some(item)) => item,
        Ok(None) => return Ok(None),
        Err(()) => {
            skipped.push(DocSkip {
                id: None,
                reason: DocError::Invalid,
            });
            return Ok(None);
        }
    };
    let rel = item.key.strip_prefix(prefix).ok_or(DocError::OutOfScope)?;
    if !prefix.is_empty() && rel.is_empty() {
        // A key equal to the configured directory marker is outside its descendants.
        return Ok(None);
    }
    if logical_path(rel).is_err()
        || !object_store::path::Path::parse(&item.key)
            .is_ok_and(|parsed| parsed.as_ref() == item.key)
    {
        skipped.push(DocSkip {
            id: (!rel.is_empty()).then(|| rel.to_owned()),
            reason: DocError::Invalid,
        });
        return Ok(None);
    }
    Ok(Some(item))
}

fn read_entry(
    kind: Kind,
    bytes: &[u8],
    prefix: &str,
) -> std::result::Result<Option<ListedObject>, ()> {
    if kind == Kind::AzBlob {
        let item: AzureObject = quick_xml::de::from_reader(bytes).map_err(|_| ())?;
        let name = item.name.ok_or(())?;
        let key = name.key.filter(|_| !name.encoded).ok_or(())?;
        let props = item.properties.unwrap_or_default();
        if key == prefix || props.resource_type.as_deref() == Some("directory") {
            return Ok(None);
        }
        Ok(Some(ListedObject {
            key,
            size: props.size.and_then(|value| value.parse().ok()),
            modified: props
                .last_modified
                .and_then(|value| DateTime::parse_from_rfc2822(&value).ok())
                .map(|date| date.with_timezone(&Utc)),
            etag: etag(kind, props.e_tag.as_deref()).ok(),
            generation: None,
            media: props.content_type,
            encoding: props.content_encoding,
        }))
    } else {
        let item: BucketObject = quick_xml::de::from_reader(bytes).map_err(|_| ())?;
        Ok(Some(ListedObject {
            key: item.key.ok_or(())?,
            size: item.size.and_then(|value| value.parse().ok()),
            modified: item.last_modified.and_then(|value| value.parse().ok()),
            etag: etag(kind, item.e_tag.as_deref()).ok(),
            generation: item
                .generation
                .filter(|_| kind == Kind::Gcs)
                .and_then(|value| crate::generation(&value).ok()),
            media: None,
            encoding: None,
        }))
    }
}
