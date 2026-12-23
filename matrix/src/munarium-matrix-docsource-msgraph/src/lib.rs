// SPDX-License-Identifier: Apache-2.0
//! Microsoft Graph v1.0 document sources for SharePoint Online and OneDrive.

#![forbid(unsafe_code)]

mod auth;
mod delta;
mod hashes;
mod http;
mod model;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use munarium_matrix_docsource::{
    http::RetryPolicy, AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocError,
    DocLimits, DocPosture, DocumentListing, DocumentRef, DocumentSource, DocumentSyncPage,
    FetchedDocument, KnownDocument, KnownDocumentLookup, LogicalPath, ReadPrincipal, Result,
};
use percent_encoding::percent_decode_str;
use reqwest::{
    header::{CONTENT_ENCODING, CONTENT_TYPE, ETAG, LOCATION},
    StatusCode, Url,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::time::{timeout_at, Instant};
use uuid::Uuid;

pub use auth::{Auth, SecretRef};
use auth::{Credentials, HostedIdentitySource};
use http::Http;
use model::{Collection, Drive, DriveItem, Permission};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    SharePoint,
    OneDrive,
}

#[derive(Clone, Serialize)]
pub enum Scope {
    /// All document libraries visible to this application in one site.
    Site { site_id: String },
    /// An explicit drive ID, optionally restricted to a folder by item ID.
    Drive {
        drive_id: String,
        folder_id: Option<String>,
    },
}

pub struct Config {
    pub kind: Kind,
    pub tenant_id: Uuid,
    pub scope: Scope,
    pub auth: Auth,
    pub allow_hosts: Vec<String>,
}

struct Endpoints {
    graph: Url,
    authority: Url,
    imds: Url,
    hosted: HostedIdentitySource,
}

/// A read-only connector. The cursor holds positions, and Matrix holds document state.
pub struct GraphSource {
    kind: Kind,
    scope: Scope,
    scope_id: String,
    cursor_binding: String,
    identity: String,
    http: Http,
}

impl fmt::Debug for GraphSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GraphSource")
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

impl GraphSource {
    pub fn new(config: Config) -> Result<Self> {
        Self::open(
            config,
            Endpoints {
                graph: Url::parse("https://graph.microsoft.com/").map_err(|_| DocError::Invalid)?,
                authority: Url::parse("https://login.microsoftonline.com/")
                    .map_err(|_| DocError::Invalid)?,
                imds: Url::parse(auth::IMDS_ENDPOINT).map_err(|_| DocError::Invalid)?,
                hosted: HostedIdentitySource::Environment,
            },
            RetryPolicy::default(),
        )
    }

    /// The scope identity to use in the Matrix document-source asset.
    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }

    fn open(config: Config, endpoints: Endpoints, retry: RetryPolicy) -> Result<Self> {
        match &config.scope {
            Scope::Site { site_id }
                if matches!(config.kind, Kind::SharePoint) && valid_site_id(site_id) => {}
            Scope::Drive {
                drive_id,
                folder_id,
            } if valid_component(drive_id) && folder_id.as_deref().is_none_or(valid_component) => {}
            _ => return Err(DocError::Invalid),
        }
        if config.tenant_id.is_nil() {
            return Err(DocError::Invalid);
        }
        let identity = config.auth.identity();
        let scope_id = fingerprint(&(
            endpoints.graph.as_str(),
            config.kind,
            config.tenant_id,
            &config.scope,
        ))?;
        let cursor_binding = fingerprint(&(&scope_id, &identity, endpoints.authority.as_str()))?;
        let http = Http::new(
            endpoints.graph,
            config.allow_hosts,
            Credentials {
                auth: config.auth,
                tenant: config.tenant_id,
                authority: endpoints.authority,
                imds: endpoints.imds,
                hosted: endpoints.hosted,
            },
            retry,
        )?;
        Ok(Self {
            kind: config.kind,
            scope: config.scope,
            scope_id,
            cursor_binding,
            identity,
            http,
        })
    }

    fn folder_id(&self) -> Option<&str> {
        match &self.scope {
            Scope::Drive { folder_id, .. } => folder_id.as_deref(),
            Scope::Site { .. } => None,
        }
    }

    fn route(&self, parts: &[&str]) -> Result<Url> {
        let mut url = self.http.graph().clone();
        url.path_segments_mut()
            .map_err(|_| DocError::Invalid)?
            .pop_if_empty()
            .push("v1.0")
            .extend(parts);
        Ok(url)
    }

    fn item_route(&self, drive: &str, id: &str, tail: Option<&str>) -> Result<Url> {
        let mut parts = vec!["drives", drive, "items", id];
        parts.extend(tail);
        self.route(&parts)
    }

    fn continuation(&self, value: &str, resource: Continuation<'_>) -> Result<Url> {
        let url = Url::parse(value).map_err(|_| DocError::Invalid)?;
        // The production Graph origin is fixed to HTTPS. Bind the origin and
        // resource, then send the vendor's path and query without rebuilding either.
        self.http.check_graph(&url)?;
        if unsafe_continuation_path(value)
            || !resource.matches_path(url.path())
            || url.query_pairs().any(|(key, val)| {
                // Cursors must never carry a bearer credential.
                key.eq_ignore_ascii_case("access_token") || is_latest(&key, &val)
            })
            || url.path_segments().into_iter().flatten().any(|segment| {
                percent_decode_str(segment)
                    .decode_utf8()
                    .is_ok_and(|segment| {
                        segment
                            .split_once('(')
                            .and_then(|(_, arguments)| arguments.strip_suffix(')'))
                            .is_some_and(|arguments| {
                                arguments
                                    .split(',')
                                    .filter_map(|argument| argument.split_once('='))
                                    .any(|(key, value)| is_latest(key, value))
                            })
                    })
            })
        {
            return Err(DocError::OutOfScope);
        }
        Ok(url)
    }

    async fn drives(&self, deadline: Instant) -> Result<BTreeSet<String>> {
        let site_id = match &self.scope {
            Scope::Site { site_id } => site_id,
            Scope::Drive { drive_id, .. } => return Ok(BTreeSet::from([drive_id.clone()])),
        };
        let route = self.route(&["sites", site_id, "drives"])?;
        let mut url = route.clone();
        let mut seen_links = BTreeSet::new();
        let mut ids = BTreeSet::new();
        loop {
            if !seen_links.insert(url.clone()) {
                return Err(DocError::Invalid);
            }
            let page = self.read_libraries(site_id, url, deadline).await?;
            ids.extend(page.ids);
            match page.next {
                Some(link) => url = link,
                None => return Ok(ids),
            }
        }
    }

    async fn read_libraries(&self, site: &str, url: Url, deadline: Instant) -> Result<LibraryPage> {
        let page: Collection<Drive> = http::json(self.http.get(url, deadline).await?).await?;
        if page.delta.is_some() || page.value.iter().any(|drive| !valid_component(&drive.id)) {
            return Err(DocError::Invalid);
        }
        let next = page
            .next
            .as_deref()
            .map(|link| self.continuation(link, Continuation::SiteDrives(site)))
            .transpose()?;
        Ok(LibraryPage {
            ids: page.value.into_iter().map(|drive| drive.id).collect(),
            next,
        })
    }

    async fn metadata(
        &self,
        drive: &str,
        id: &str,
        deadline: Instant,
    ) -> Result<Option<DriveItem>> {
        let mut url = self.item_route(drive, id, None)?;
        url.query_pairs_mut().append_pair("$select", "id,name,size,lastModifiedDateTime,parentReference,eTag,cTag,file,folder,root,deleted,remoteItem,package");
        let response = self.http.get(url, deadline).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let item: DriveItem = http::json(response).await?;
        if item.id != id {
            return Err(DocError::OutOfScope);
        }
        item.check_drive(drive)?;
        Ok(item.deleted.is_none().then_some(item))
    }

    async fn locate(
        &self,
        drive: &str,
        item: &DriveItem,
        folders: &mut BTreeMap<String, Folder>,
        deadline: Instant,
    ) -> Result<Location> {
        let mut ancestor = item
            .parent_reference
            .as_ref()
            .and_then(|parent| parent.id.clone())
            .ok_or(DocError::Invalid)?;
        let mut ancestors = Vec::new();
        let mut names = vec![item.name.clone().ok_or(DocError::Invalid)?];
        let mut in_scope = self.folder_id().is_none();
        loop {
            if !valid_component(&ancestor) || ancestor == item.id || ancestors.contains(&ancestor) {
                return Err(DocError::Invalid);
            }
            if !folders.contains_key(&ancestor) {
                let metadata = self
                    .metadata(drive, &ancestor, deadline)
                    .await?
                    .ok_or(DocError::Unavailable)?;
                if metadata.folder.is_none() || metadata.remote_item.is_some() {
                    return Err(DocError::OutOfScope);
                }
                folders.insert(
                    ancestor.clone(),
                    Folder {
                        name: metadata.name.ok_or(DocError::Invalid)?,
                        parent: metadata.parent_reference.and_then(|parent| parent.id),
                        root: metadata.root.is_some(),
                    },
                );
            }
            let folder = &folders[&ancestor];
            if Some(ancestor.as_str()) == self.folder_id() {
                in_scope = true;
            } else if !folder.root && (self.folder_id().is_none() || !in_scope) {
                names.push(folder.name.clone());
            }
            ancestors.push(ancestor);
            if folder.root {
                break;
            }
            ancestor = folder.parent.clone().ok_or(DocError::Invalid)?;
        }
        let path = in_scope.then(|| {
            if names.iter().any(|name| name.contains('/')) {
                return Err(DocError::Invalid);
            }
            if matches!(self.scope, Scope::Site { .. }) {
                names.push(drive.to_owned());
            }
            names.reverse();
            LogicalPath::new(names.join("/"))
        });
        Ok(Location { path, ancestors })
    }

    async fn permissions(
        &self,
        drive: &str,
        item: &str,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let mut url = self.item_route(drive, item, Some("permissions"))?;
        let mut seen_links = BTreeSet::new();
        let mut principals = BTreeMap::new();
        let now = Utc::now();
        loop {
            if !seen_links.insert(url.clone()) {
                return Err(DocError::Invalid);
            }
            let page: Collection<Permission> =
                http::json(self.http.get(url, deadline).await?).await?;
            for permission in page.value {
                permission.add_principals(drive, item, now, &mut principals)?;
            }
            match page.next {
                Some(link) => {
                    url = self.continuation(&link, Continuation::Permissions { drive, item })?
                }
                None => return Ok(principals.into_values().collect()),
            }
        }
    }

    async fn fetch_inner(
        &self,
        item: &DocumentRef,
        limits: DocLimits,
        deadline: Instant,
    ) -> Result<FetchedDocument> {
        let (drive, id) = item.id.split_once(':').ok_or(DocError::OutOfScope)?;
        if item.scope != self.scope_id || !valid_component(drive) || !valid_component(id) {
            return Err(DocError::OutOfScope);
        }
        if self.scope_is_wrong(drive, deadline).await? {
            return Err(DocError::OutOfScope);
        }
        if item.size.is_some_and(|size| size > limits.max_bytes) {
            return Err(DocError::TooLarge);
        }
        let metadata = self
            .metadata(drive, id, deadline)
            .await?
            .ok_or(DocError::VersionChanged)?;
        self.check_fetch_metadata(drive, item, &metadata, deadline)
            .await?;

        let mut response = self
            .http
            .get(self.item_route(drive, id, Some("content"))?, deadline)
            .await?;
        // Graph's preauthenticated Location needs the allowlist, but no bearer.
        if response.status() == StatusCode::FOUND {
            let link = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(DocError::Invalid)?;
            response = self
                .http
                .download(Url::parse(link).map_err(|_| DocError::Invalid)?, deadline)
                .await?;
        }
        if response.status() == StatusCode::NOT_FOUND {
            return Err(DocError::VersionChanged);
        }
        http::expect_ok(&response)?;
        if let Some(tag) = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .filter(|tag| tag.len() > 2 && tag.starts_with('"') && tag.ends_with('"'))
        {
            metadata.check_download_tag(tag)?;
        }
        if response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|value| value != "identity")
        {
            return Err(DocError::UnsupportedMedia);
        }
        let media = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        if !media.is_some_and(|media| {
            media.eq_ignore_ascii_case(&item.media_type)
                || media.eq_ignore_ascii_case("application/octet-stream")
        }) {
            return Err(DocError::UnsupportedMedia);
        }
        let bytes = http::bytes(response, limits.max_bytes).await?;
        if item.size.is_some_and(|size| size != bytes.len() as u64) {
            return Err(DocError::VersionChanged);
        }
        let current = self
            .metadata(drive, id, deadline)
            .await?
            .ok_or(DocError::VersionChanged)?;
        if current.etag != metadata.etag || current.ctag != metadata.ctag {
            return Err(DocError::VersionChanged);
        }
        self.check_fetch_metadata(drive, item, &current, deadline)
            .await?;
        if let Some(hashes) = metadata.hashes() {
            hashes.verify(&bytes)?;
        }
        if let Some(hashes) = current
            .hashes()
            .filter(|hashes| Some(*hashes) != metadata.hashes())
        {
            hashes.verify(&bytes)?;
        }
        let fetched = FetchedDocument {
            bytes,
            media_type: item.media_type.clone(),
            version: item.version.clone(),
        };
        fetched.validate(item, limits.max_bytes)?;
        Ok(fetched)
    }

    async fn scope_is_wrong(&self, drive: &str, deadline: Instant) -> Result<bool> {
        Ok(match &self.scope {
            Scope::Drive { drive_id, .. } => drive != drive_id,
            Scope::Site { .. } => !self.drives(deadline).await?.contains(drive),
        })
    }

    async fn check_fetch_metadata(
        &self,
        drive: &str,
        item: &DocumentRef,
        metadata: &DriveItem,
        deadline: Instant,
    ) -> Result<()> {
        if self.folder_id().is_some() {
            self.locate(drive, metadata, &mut BTreeMap::new(), deadline)
                .await?
                .path
                .ok_or(DocError::OutOfScope)??;
        }
        munarium_matrix_docsource::verify_version(&item.version, metadata.version()?)?;
        if item.export_media_type.is_some() || item.media_type != metadata.media()? {
            return Err(DocError::UnsupportedMedia);
        }
        Ok(())
    }
}

struct Folder {
    name: String,
    parent: Option<String>,
    root: bool,
}

struct Location {
    path: Option<Result<LogicalPath>>,
    ancestors: Vec<String>,
}

struct LibraryPage {
    ids: BTreeSet<String>,
    next: Option<Url>,
}

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| DocError::Invalid)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= 1024
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.!~,".contains(&byte))
}

fn valid_component(id: &str) -> bool {
    valid_id(id) && !id.contains(',')
}

fn valid_site_id(id: &str) -> bool {
    let mut parts = id.split(',');
    let (Some(host), Some(collection), Some(site), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        && Uuid::parse_str(collection).is_ok()
        && Uuid::parse_str(site).is_ok()
}

#[derive(Clone, Copy)]
enum Continuation<'a> {
    DriveDelta(&'a str),
    SiteDrives(&'a str),
    Permissions { drive: &'a str, item: &'a str },
    Children { drive: &'a str, item: &'a str },
}

impl Continuation<'_> {
    fn matches_path(self, path: &str) -> bool {
        let Some(path) = path.strip_prefix("/v1.0/") else {
            return false;
        };
        let mut segments = path
            .strip_suffix('/')
            .unwrap_or(path)
            .split('/')
            .map(|segment| percent_decode_str(segment).decode_utf8().ok());
        let Some(collection) = segments.next().flatten() else {
            return false;
        };
        let drive = match self {
            Self::SiteDrives(site) => {
                return collection == "sites"
                    && segments
                        .next()
                        .flatten()
                        .is_some_and(|id| id.eq_ignore_ascii_case(site))
                    && segments.next().flatten().as_deref() == Some("drives")
                    && segments.next().is_none();
            }
            Self::DriveDelta(drive)
            | Self::Permissions { drive, .. }
            | Self::Children { drive, .. } => drive,
        };
        let same_drive = if collection == "drives" {
            segments.next().flatten().as_deref() == Some(drive)
        } else {
            collection
                .strip_prefix("drives('")
                .and_then(|key| key.strip_suffix("')"))
                == Some(drive)
        };
        if !same_drive {
            return false;
        }
        match self {
            Self::DriveDelta(_) => segments.next().is_some(),
            Self::Permissions { item, .. } | Self::Children { item, .. } => {
                let relation = match self {
                    Self::Permissions { .. } => "permissions",
                    _ => "children",
                };
                let Some(collection) = segments.next().flatten() else {
                    return false;
                };
                let same_item = if collection == "items" {
                    segments.next().flatten().as_deref() == Some(item)
                } else {
                    collection
                        .strip_prefix("items('")
                        .and_then(|key| key.strip_suffix("')"))
                        == Some(item)
                };
                same_item
                    && segments.next().flatten().as_deref() == Some(relation)
                    && segments.next().is_none()
            }
            Self::SiteDrives(_) => false,
        }
    }
}

// URL parsing removes dot segments and can erase empty userinfo. Reject both
// on the supplied link so normalization cannot obscure a resource change.
fn unsafe_continuation_path(value: &str) -> bool {
    let Some((_, address)) = value.split_once("://") else {
        return true;
    };
    let raw = address.split(['?', '#']).next().unwrap_or_default();
    let mut segments = raw.split('/');
    let authority = segments.next().unwrap_or_default();
    authority.is_empty()
        || authority.contains('@')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || segments.any(|segment| {
            percent_decode_str(segment)
                .decode_utf8()
                .is_ok_and(|segment| matches!(segment.as_ref(), "." | ".."))
        })
}

fn is_latest(key: &str, value: &str) -> bool {
    let key = key.trim().trim_start_matches('(');
    (key.eq_ignore_ascii_case("token") || key.eq_ignore_ascii_case("$deltatoken"))
        && value
            .trim()
            .trim_end_matches(')')
            .trim()
            .trim_matches('\'')
            .eq_ignore_ascii_case("latest")
}

fn deadline(timeout: Duration) -> Result<Instant> {
    Instant::now().checked_add(timeout).ok_or(DocError::Invalid)
}

struct UnknownDocuments;

#[async_trait]
impl KnownDocumentLookup for UnknownDocuments {
    async fn lookup(&mut self, _item_id: &str) -> Result<Option<KnownDocument>> {
        Ok(None)
    }
}

#[async_trait]
impl DocumentSource for GraphSource {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::SharePoint => "sharepoint",
            Kind::OneDrive => "onedrive",
        }
    }

    fn connector_version(&self) -> &'static str {
        "1"
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FeedWithDeletions,
            acl_support: AclSupport::Inherited,
            native_export: false,
            version_pinning: true,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        let deadline = deadline(CALL_TIMEOUT)?;
        timeout_at(deadline, async {
            match &self.scope {
                Scope::Site { .. } => { self.drives(deadline).await?; }
                Scope::Drive { drive_id, folder_id: Some(folder_id) } => {
                    let item = self.metadata(drive_id, folder_id, deadline).await?.ok_or(DocError::OutOfScope)?;
                    if item.folder.is_none() || item.remote_item.is_some() { return Err(DocError::OutOfScope); }
                }
                Scope::Drive { drive_id, folder_id: None } => {
                    let response = self.http.get(self.route(&["drives", drive_id, "root"])?, deadline).await?;
                    let root: DriveItem = http::json(response).await?;
                    root.check_drive(drive_id)?;
                    if root.root.is_none() || root.folder.is_none() { return Err(DocError::OutOfScope); }
                }
            }
            Ok(DocPosture { identity: self.identity.clone(), granted_scopes: vec![], read_only_proven: false,
                warning: Some("Configure read-only Entra application roles and selected-site grants. Graph access tokens do not prove effective read-only posture to Matrix.".into()) })
        }).await.map_err(|_| DocError::Unavailable)?
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        Ok(self
            .list_page(cursor, limits, &mut UnknownDocuments)
            .await?
            .page)
    }

    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        let page = self.list_sync_page(cursor, limits, known).await?;
        Ok(page.listing.listing)
    }

    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        let deadline = deadline(limits.timeout)?;
        timeout_at(deadline, self.list_inner(cursor, limits, known, deadline))
            .await
            .map_err(|_| DocError::Unavailable)?
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        let deadline = deadline(limits.timeout)?;
        timeout_at(deadline, self.fetch_inner(item, limits, deadline))
            .await
            .map_err(|_| DocError::Unavailable)?
    }
}

#[cfg(test)]
mod tests;
