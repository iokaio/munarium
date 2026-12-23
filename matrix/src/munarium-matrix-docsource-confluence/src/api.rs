// SPDX-License-Identifier: Apache-2.0
use std::{collections::BTreeSet, time::Duration};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use munarium_matrix_docsource::{
    http::HttpResponse, verify_version, DocError, DocumentRef, FetchedDocument, Result,
    MAX_RETRY_AFTER,
};
use reqwest::{header, Method, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use tokio::time::Instant;

use crate::{auth::basic, markdown, request_timeout, Confluence, RequestAuth, SpaceSelector};

const JSON_LIMIT: u64 = 16 * 1024 * 1024;
const REDIRECTS: usize = 4;
pub(crate) const MARKDOWN: &str = "text/markdown";
pub(crate) const ADF: &str = "application/json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Page,
    Blog,
    Attachment,
}

impl Kind {
    pub(crate) fn collection(self) -> &'static str {
        match self {
            Self::Page => "pages",
            Self::Blog => "blogposts",
            Self::Attachment => "attachments",
        }
    }
    pub(crate) fn from_cql(value: &str) -> Result<Self> {
        match value {
            "page" => Ok(Self::Page),
            "blogpost" => Ok(Self::Blog),
            "attachment" => Ok(Self::Attachment),
            _ => Err(DocError::Invalid),
        }
    }
    pub(crate) fn document_id(self, id: &str) -> String {
        let id = if self == Self::Attachment {
            id.strip_prefix("att").unwrap_or(id)
        } else {
            id
        };
        format!("{}:{id}", self.collection())
    }
}

pub(crate) fn numeric_id(id: &str) -> bool {
    !id.starts_with('0')
        && !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && id.parse::<i64>().is_ok()
}

#[derive(Deserialize)]
pub(crate) struct Space {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) status: Status,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Current,
    Historical,
    Draft,
    Trashed,
    Archived,
    Deleted,
    Any,
    #[serde(other)]
    Unknown,
}

impl Status {
    pub(crate) fn is_deleted(self) -> Result<bool> {
        match self {
            Self::Current => Ok(false),
            Self::Trashed | Self::Archived | Self::Deleted => Ok(true),
            Self::Historical | Self::Draft | Self::Any | Self::Unknown => Err(DocError::Invalid),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Version {
    number: Option<u64>,
    pub(crate) created_at: Option<DateTime<Utc>>,
}

impl Version {
    pub(crate) fn listing(&self) -> Option<(String, DateTime<Utc>)> {
        Some((self.number()?.to_string(), self.created_at?))
    }

    fn number(&self) -> Option<u64> {
        self.number.filter(|number| *number > 0)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Content {
    pub(crate) id: String,
    pub(crate) space_id: String,
    pub(crate) status: Status,
    pub(crate) title: Option<String>,
    #[serde(default, deserialize_with = "parent_id")]
    pub(crate) parent_id: ParentId,
    pub(crate) version: Option<Version>,
    body: Option<Body>,
}

#[derive(Default)]
pub(crate) enum ParentId {
    #[default]
    Unknown,
    Root,
    Item(String),
}

fn parent_id<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<ParentId, D::Error> {
    Ok(Option::<String>::deserialize(input)?.map_or(ParentId::Root, ParentId::Item))
}

impl Content {
    pub(crate) fn check(&self, space: &Space, id: Option<&str>) -> Result<()> {
        if self.space_id != space.id || id.is_some_and(|id| id != self.id) {
            return Err(DocError::OutOfScope);
        }
        if !numeric_id(&self.id) || matches!(&self.parent_id, ParentId::Item(id) if !numeric_id(id))
        {
            return Err(DocError::Invalid);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Body {
    atlas_doc_format: Option<Representation>,
}

#[derive(Deserialize)]
struct Representation {
    representation: Option<String>,
    value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Attachment {
    pub(crate) id: String,
    pub(crate) status: Status,
    pub(crate) title: Option<String>,
    page_id: Option<String>,
    blog_post_id: Option<String>,
    custom_content_id: Option<String>,
    pub(crate) media_type: Option<String>,
    pub(crate) file_size: Option<u64>,
    pub(crate) version: Option<Version>,
}

impl Attachment {
    pub(crate) fn numeric_id(&self) -> Result<&str> {
        let id = self.id.strip_prefix("att").unwrap_or(&self.id);
        if !numeric_id(id) {
            return Err(DocError::Invalid);
        }
        Ok(id)
    }

    pub(crate) fn parent(&self) -> Result<(Kind, &str)> {
        match (&self.page_id, &self.blog_post_id, &self.custom_content_id) {
            (Some(id), None, None) if numeric_id(id) => Ok((Kind::Page, id)),
            (None, Some(id), None) if numeric_id(id) => Ok((Kind::Blog, id)),
            (Some(_), None, None) | (None, Some(_), None) | (None, None, None) => {
                Err(DocError::Invalid)
            }
            _ => Err(DocError::OutOfScope),
        }
    }

    pub(crate) fn is_custom_content(&self) -> bool {
        self.page_id.is_none() && self.blog_post_id.is_none() && self.custom_content_id.is_some()
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    results: Vec<T>,
    #[serde(rename = "_links")]
    links: Option<Links>,
}

#[derive(Default, Deserialize)]
struct Links {
    next: Option<String>,
}

pub(crate) struct Slice<T> {
    pub(crate) rows: Vec<T>,
    pub(crate) next: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    Json,
    Permissions,
    Download,
}

impl Confluence {
    async fn get(&self, url: Url, read: Read) -> Result<HttpResponse> {
        if url.origin() != self.base.origin() || !url.path().starts_with(self.base.path()) {
            return Err(DocError::OutOfScope);
        }
        if let Some(retry_after) = self
            .quota_reset
            .lock()
            .await
            .and_then(|reset| reset.checked_duration_since(Instant::now()))
        {
            return Err(DocError::Throttled { retry_after });
        }
        let mut request = self.http.request(Method::GET, url);
        if read != Read::Download {
            request = request.header(
                header::ACCEPT,
                header::HeaderValue::from_static("application/json"),
            );
        }
        if let RequestAuth::Basic { email, token } = &self.auth {
            request = request.header(header::AUTHORIZATION, basic(email, token)?);
        }
        let response = self
            .http
            .send_with_status(request, request_timeout())
            .await
            .map_err(|error| {
                // Atlassian masks permission denials as 404 on these ACL routes.
                if read == Read::Permissions && error.status == Some(StatusCode::NOT_FOUND) {
                    DocError::Denied
                } else {
                    error.reason
                }
            })?;
        let now = Utc::now();
        if let Some(delay) = successful_quota_reset(response.headers(), now)
            .and_then(|reset| (reset - now).to_std().ok())
        {
            let reset = Instant::now() + delay.min(MAX_RETRY_AFTER);
            let mut blocked = self.quota_reset.lock().await;
            *blocked = Some(blocked.map_or(reset, |previous| previous.max(reset)));
        }
        Ok(response)
    }

    async fn json<T: DeserializeOwned>(&self, url: Url, read: Read) -> Result<T> {
        let response = self.get(url, read).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Invalid);
        }
        response.json(JSON_LIMIT).await
    }

    pub(crate) async fn detail<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let url = self.url(path, query)?;
        self.json(url, Read::Json).await
    }

    pub(crate) async fn permission_detail<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        self.json(self.url(path, query)?, Read::Permissions).await
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let mut url = self.base.join(path).map_err(|_| DocError::Invalid)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    pub(crate) async fn slice<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        cursor: Option<&str>,
    ) -> Result<Slice<T>> {
        self.read_slice(path, query, cursor, Read::Json).await
    }

    async fn read_slice<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        cursor: Option<&str>,
        read: Read,
    ) -> Result<Slice<T>> {
        let initial = self.url(path, query)?;
        let url = match cursor {
            Some(link) => self.page_url(&initial, path, link)?,
            None => initial,
        };
        let response = self.get(url.clone(), read).await?;
        if response.status() != StatusCode::OK {
            return Err(DocError::Invalid);
        }
        let link_headers: Vec<_> = response
            .headers()
            .get_all(header::LINK)
            .iter()
            .cloned()
            .collect();
        let envelope: Envelope<T> = response.json(JSON_LIMIT).await?;
        let next = match envelope.links.and_then(|links| links.next) {
            Some(link) => Some(self.page_url(&url, path, &link)?.into()),
            None => self.header_next(&url, path, &link_headers)?,
        };
        if next.as_deref() == Some(url.as_str()) {
            return Err(DocError::Invalid);
        }
        Ok(Slice {
            rows: envelope.results,
            next,
        })
    }

    fn header_next(
        &self,
        url: &Url,
        path: &str,
        headers: &[header::HeaderValue],
    ) -> Result<Option<String>> {
        let mut next = None;
        for header in headers {
            let header = header.to_str().map_err(|_| DocError::Invalid)?;
            for part in header.split('<').skip(1) {
                let (link, params) = part.split_once('>').ok_or(DocError::Invalid)?;
                if params
                    .trim()
                    .trim_end_matches(',')
                    .split(';')
                    .any(|param| matches!(param.trim(), "rel=next" | "rel=\"next\""))
                {
                    merge_next(&mut next, self.page_url(url, path, link)?.into())?;
                }
            }
        }
        Ok(next)
    }

    fn page_url(&self, url: &Url, path: &str, link: &str) -> Result<Url> {
        let mut next = url.join(link).map_err(|_| DocError::Invalid)?;
        if next.origin() != url.origin()
            || !next.username().is_empty()
            || next.password().is_some()
            || next.fragment().is_some()
        {
            return Err(DocError::OutOfScope);
        }
        // Atlassian may return a deployment-relative path, with the gateway
        // prefix or `/wiki` omitted. Reattach only that known routing prefix.
        if next.path() != url.path() {
            if !link.starts_with('/')
                || link.starts_with("//")
                || (next.path() != format!("/wiki/{path}") && next.path() != format!("/{path}"))
            {
                return Err(DocError::OutOfScope);
            }
            next.set_path(url.path());
        }
        Ok(next)
    }

    pub(crate) async fn all_permissions<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<T>> {
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        let mut cursor = None;
        loop {
            let page: Slice<T> = self
                .read_slice(path, query, cursor.as_deref(), Read::Permissions)
                .await?;
            rows.extend(page.rows);
            let Some(next) = page.next else {
                return Ok(rows);
            };
            if !seen.insert(next.clone()) {
                return Err(DocError::Invalid);
            }
            cursor = Some(next);
        }
    }

    pub(crate) async fn resolve_space(&self) -> Result<Space> {
        let space = match &self.space {
            SpaceSelector::Id(id) => {
                let space: Space = self.detail(&format!("api/v2/spaces/{id}"), &[]).await?;
                if space.id != id.to_string() {
                    return Err(DocError::OutOfScope);
                }
                space
            }
            SpaceSelector::Key(key) => {
                let mut page: Slice<Space> = self
                    .slice("api/v2/spaces", &[("keys", key), ("limit", "2")], None)
                    .await?;
                if page.rows.len() != 1 || page.next.is_some() {
                    return Err(DocError::OutOfScope);
                }
                let space = page.rows.pop().ok_or(DocError::OutOfScope)?;
                if space.key != *key {
                    return Err(DocError::OutOfScope);
                }
                space
            }
        };
        if !numeric_id(&space.id) || !crate::safe_key(&space.key) {
            return Err(DocError::Invalid);
        }
        Ok(space)
    }

    pub(crate) async fn content(
        &self,
        kind: Kind,
        id: &str,
        query: &[(&str, &str)],
    ) -> Result<Content> {
        if kind == Kind::Attachment || !numeric_id(id) {
            return Err(DocError::Invalid);
        }
        self.detail(&format!("api/v2/{}/{id}", kind.collection()), query)
            .await
    }

    pub(crate) async fn attachment(&self, id: &str, query: &[(&str, &str)]) -> Result<Attachment> {
        let id = id.strip_prefix("att").unwrap_or(id);
        if !numeric_id(id) {
            return Err(DocError::Invalid);
        }
        let attachment: Attachment = self
            .detail(&format!("api/v2/attachments/{id}"), query)
            .await?;
        if attachment.numeric_id()? != id {
            return Err(DocError::OutOfScope);
        }
        Ok(attachment)
    }

    pub(crate) async fn fetch_document(
        &self,
        item: &DocumentRef,
        limit: u64,
    ) -> Result<FetchedDocument> {
        let scope_id = item
            .scope
            .strip_prefix(&self.scope_prefix)
            .ok_or(DocError::OutOfScope)?;
        if !numeric_id(scope_id)
            || matches!(self.space, SpaceSelector::Id(id) if id.to_string() != scope_id)
        {
            return Err(DocError::OutOfScope);
        }
        let (kind, id) = match item.id.split_once(':') {
            Some(("pages", id)) => (Kind::Page, id),
            Some(("blogposts", id)) => (Kind::Blog, id),
            Some(("attachments", id)) => (Kind::Attachment, id),
            _ => return Err(DocError::Invalid),
        };
        if !numeric_id(id) || !numeric_id(&item.version) {
            return Err(DocError::Invalid);
        }
        let space = self.resolve_space().await?;
        if space.id != scope_id || space.status != Status::Current {
            return Err(DocError::OutOfScope);
        }
        if item.size.is_some_and(|size| size > limit) {
            return Err(DocError::TooLarge);
        }
        let version_query = ("version", item.version.as_str());
        let result = if kind == Kind::Attachment {
            let live = self.attachment(id, &[]).await?;
            let (parent_kind, parent_id) = live.parent()?;
            let parent = self.content(parent_kind, parent_id, &[]).await?;
            parent.check(&space, Some(parent_id))?;
            if parent.status != Status::Current || live.status != Status::Current {
                return Err(DocError::VersionChanged);
            }
            let attachment = self.attachment(id, &[version_query]).await?;
            if attachment.parent()? != (parent_kind, parent_id) {
                return Err(DocError::OutOfScope);
            }
            if !matches!(attachment.status, Status::Current | Status::Historical) {
                return Err(DocError::VersionChanged);
            }
            let version = attachment
                .version
                .as_ref()
                .and_then(Version::number)
                .ok_or(DocError::VersionChanged)?
                .to_string();
            verify_version(&item.version, &version)?;
            let media = attachment.media_type.ok_or(DocError::UnsupportedMedia)?;
            if !valid_media(&media) || item.export_media_type.is_some() || media != item.media_type
            {
                return Err(DocError::UnsupportedMedia);
            }
            let size = attachment.file_size;
            if size.is_some_and(|size| size > limit) {
                return Err(DocError::TooLarge);
            }
            let bytes = self
                .download(
                    parent_id,
                    &attachment.id,
                    &version,
                    &media,
                    limit,
                    size.is_some(),
                )
                .await?;
            if size
                .into_iter()
                .chain(item.size)
                .any(|expected| bytes.len() as u64 != expected)
            {
                return Err(DocError::VersionChanged);
            }
            FetchedDocument {
                bytes,
                media_type: media,
                version,
            }
        } else {
            if item.media_type != ADF || item.export_media_type.as_deref() != Some(MARKDOWN) {
                return Err(DocError::UnsupportedMedia);
            }
            // The pinned historical body can remain readable after a move or archive.
            let live = self.content(kind, id, &[]).await?;
            live.check(&space, Some(id))?;
            if live.status != Status::Current {
                return Err(DocError::VersionChanged);
            }
            let pinned = self
                .content(
                    kind,
                    id,
                    &[("body-format", "atlas_doc_format"), version_query],
                )
                .await?;
            pinned.check(&space, Some(id))?;
            if !matches!(pinned.status, Status::Current | Status::Historical) {
                return Err(DocError::VersionChanged);
            }
            let version = pinned
                .version
                .as_ref()
                .and_then(Version::number)
                .ok_or(DocError::VersionChanged)?
                .to_string();
            verify_version(&item.version, &version)?;
            let body = pinned
                .body
                .and_then(|body| body.atlas_doc_format)
                .ok_or(DocError::UnsupportedMedia)?;
            if body.representation.as_deref() != Some("atlas_doc_format") {
                return Err(DocError::UnsupportedMedia);
            }
            let value = body.value.as_deref().ok_or(DocError::UnsupportedMedia)?;
            let bytes = markdown::render(value, limit)?;
            FetchedDocument {
                bytes,
                media_type: MARKDOWN.into(),
                version,
            }
        };
        result.validate(item, limit)?;
        Ok(result)
    }

    async fn download(
        &self,
        parent: &str,
        id: &str,
        version: &str,
        media: &str,
        limit: u64,
        size_verified_by_metadata: bool,
    ) -> Result<Vec<u8>> {
        let path = format!("rest/api/content/{parent}/child/attachment/{id}/download");
        let mut url = self.url(&path, &[("version", version)])?;
        let mut response = self.get(url.clone(), Read::Download).await?;
        if !download_redirect(response.status()) {
            return Err(DocError::VersionChanged);
        }
        for _ in 0..REDIRECTS {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(DocError::Invalid)?;
            url = url.join(location).map_err(|_| DocError::Invalid)?;
            response = self
                .http
                .send_without_token(
                    self.http.request(Method::GET, url.clone()),
                    request_timeout(),
                )
                .await?;
            if download_redirect(response.status()) {
                continue;
            }
            if response.status() != StatusCode::OK
                || response.headers().contains_key(header::CONTENT_RANGE)
            {
                return Err(DocError::VersionChanged);
            }
            let observed = match response.headers().get(header::CONTENT_TYPE) {
                Some(value) => value
                    .to_str()
                    .ok()
                    .and_then(|value| value.split(';').next())
                    .ok_or(DocError::UnsupportedMedia)?
                    .trim(),
                None if size_verified_by_metadata => "application/octet-stream",
                None => return Err(DocError::UnsupportedMedia),
            };
            let expected = media
                .split(';')
                .next()
                .ok_or(DocError::UnsupportedMedia)?
                .trim();
            if !observed.eq_ignore_ascii_case(expected)
                && !observed.eq_ignore_ascii_case("application/octet-stream")
            {
                return Err(DocError::UnsupportedMedia);
            }
            return response.bytes(limit).await;
        }
        Err(DocError::Invalid)
    }
}

fn download_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

// Proactive deferral on successful reads. The transport owns throttle/retry
// responses. Only exhausted policies in a successful response delay new reads.
fn successful_quota_reset(
    headers: &header::HeaderMap,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let legacy = headers
        .get("x-ratelimit-remaining")
        .filter(|value| *value == "0")
        .and_then(|_| headers.get("x-ratelimit-reset"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .parse::<DateTime<Utc>>()
                .ok()
                .or_else(|| {
                    NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%MZ")
                        .ok()
                        .map(|time| time.and_utc())
                })
                .or_else(|| DateTime::from_timestamp(value.parse().ok()?, 0))
        });
    let quota = headers
        .get_all("ratelimit")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(','))
        .filter_map(|policy| {
            let mut remaining = None;
            let mut seconds = None;
            for parameter in policy.split(';').skip(1) {
                if let Some((key, value)) = parameter.split_once('=') {
                    match key.trim() {
                        "r" => remaining = value.trim().parse::<u64>().ok(),
                        "t" => seconds = value.trim().parse::<u64>().ok(),
                        _ => {}
                    }
                }
            }
            if remaining != Some(0) {
                return None;
            }
            let delay = Duration::from_secs(seconds?.min(MAX_RETRY_AFTER.as_secs()));
            now.checked_add_signed(TimeDelta::from_std(delay).ok()?)
        });
    legacy
        .into_iter()
        .chain(quota)
        .filter(|reset| *reset > now)
        .max()
}

fn merge_next(next: &mut Option<String>, token: String) -> Result<()> {
    if next.as_ref().is_some_and(|previous| previous != &token) {
        return Err(DocError::Invalid);
    }
    *next = Some(token);
    Ok(())
}

pub(crate) fn valid_media(media: &str) -> bool {
    let Some((major, minor)) = media
        .split(';')
        .next()
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    [major, minor].iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
    }) && !media.chars().any(char::is_control)
        && !major.eq_ignore_ascii_case("inode")
}

pub(crate) fn valid_title(title: &str) -> Result<()> {
    if matches!(title, "" | "." | "..") || title.len() > 512 || title.chars().any(char::is_control)
    {
        return Err(DocError::Invalid);
    }
    Ok(())
}
