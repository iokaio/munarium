// SPDX-License-Identifier: Apache-2.0
//! A read-only Google Drive v3 source for a folder tree or a shared drive.

#![forbid(unsafe_code)]

mod auth;
mod http;
mod model;
mod sync;

use std::{collections::BTreeSet, fmt, time::Duration};

use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use munarium_matrix_docsource::{
    verify_version, AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocChange,
    DocError, DocLimits, DocPosture, DocumentListing, DocumentListingWithProvenance,
    DocumentProvenance, DocumentRef, DocumentSource, DocumentSyncPage, FetchedDocument,
    KnownDocumentLookup, LogicalPath, ReadPrincipal, Result,
};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, CACHE_CONTROL},
    Response,
};
use tokio::{sync::Mutex, time::Instant};

use auth::{Endpoints, Token};
use http::{at, bytes, json, Failure, Http, META_LIMIT};
use model::{
    check_id, check_opaque_id, export_type, About, File, Permission, PermissionPage, EXPORT_LIMIT,
    FILE_FIELDS, FOLDER, PERMISSION_FIELDS,
};

pub use auth::{DriveAccess, DriveAuth};

const DEFAULT_RECONCILIATION_INTERVAL: TimeDelta = TimeDelta::hours(24);

#[derive(Clone, Debug)]
pub enum DriveRoot {
    MyDriveFolder { folder_id: String },
    SharedDrive { drive_id: String },
}

impl DriveRoot {
    fn id(&self) -> &str {
        match self {
            Self::MyDriveFolder { folder_id } => folder_id,
            Self::SharedDrive { drive_id } => drive_id,
        }
    }

    fn drive_id(&self) -> Option<&str> {
        match self {
            Self::MyDriveFolder { .. } => None,
            Self::SharedDrive { drive_id } => Some(drive_id),
        }
    }

    fn contains(&self, file: &File) -> bool {
        // The shared drive ID is also the ID of its top-level folder.
        file.drive_id.as_deref() == self.drive_id()
            || (self.drive_id() == Some(file.id.as_str()) && file.drive_id.is_none())
    }
}

pub struct DriveConfig {
    pub root: DriveRoot,
    /// Stable Drive permission ID of the identity expected in about.get.
    pub expected_permission_id: String,
    pub access: DriveAccess,
    pub auth: DriveAuth,
    pub allow_hosts: Vec<String>,
}

pub struct GoogleDrive {
    config: DriveConfig,
    scope: String,
    http: Http,
    endpoints: Endpoints,
    token: Mutex<Option<Token>>,
    reconciliation_interval: TimeDelta,
}

/// Provenance for bytes obtained through Drive's native export endpoint.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveExportProvenance {
    pub file_id: String,
    pub version: String,
    pub source_media_type: String,
    pub media_type: String,
}

enum ScopePath {
    Absent,
    Unrepresentable,
    Present(LogicalPath),
}

impl ScopePath {
    fn require(self) -> Result<LogicalPath> {
        match self {
            Self::Absent => Err(DocError::OutOfScope),
            Self::Unrepresentable => Err(DocError::Invalid),
            Self::Present(path) => Ok(path),
        }
    }
}

impl fmt::Debug for GoogleDrive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleDrive").finish_non_exhaustive()
    }
}

impl GoogleDrive {
    pub fn new(config: DriveConfig) -> Result<Self> {
        Self::with_endpoints(config, Endpoints::google())
    }

    /// Set the interval between full reconciliations for this scope. Defaults to
    /// 24 hours. The interval must be positive and fit in a chrono TimeDelta.
    pub fn with_reconciliation_interval(mut self, interval: Duration) -> Result<Self> {
        self.reconciliation_interval =
            TimeDelta::from_std(interval).map_err(|_| DocError::Invalid)?;
        if self.reconciliation_interval.is_zero() {
            return Err(DocError::Invalid);
        }
        Ok(self)
    }

    fn with_endpoints(config: DriveConfig, endpoints: Endpoints) -> Result<Self> {
        check_id(config.root.id())?;
        check_opaque_id(&config.expected_permission_id)?;
        let kind = if config.root.drive_id().is_some() {
            "shared"
        } else {
            "my"
        };
        let scope = format!(
            "gdrive:{kind}:{}:{}",
            scope_component(&config.expected_permission_id),
            scope_component(config.root.id())
        );
        let http = Http::new(config.allow_hosts.clone())?;
        Ok(Self {
            config,
            scope,
            http,
            endpoints,
            token: Mutex::new(None),
            reconciliation_interval: DEFAULT_RECONCILIATION_INTERVAL,
        })
    }

    async fn authorization(
        &self,
        deadline: Instant,
        rejected: Option<&HeaderValue>,
    ) -> Result<HeaderValue> {
        let mut cached = self.token.lock().await;
        if let Some(token) = &*cached {
            if token.expires > Utc::now() + chrono::Duration::seconds(60)
                && Some(&token.bearer) != rejected
            {
                return Ok(token.bearer.clone());
            }
        }
        *cached = None;
        let token = self
            .config
            .auth
            .issue(&self.http, &self.endpoints, self.config.access, deadline)
            .await?;
        if token.expires <= Utc::now() {
            return Err(DocError::Denied);
        }
        let request = self
            .http
            .client
            .get(at(&self.endpoints.drive, &["about"]))
            .query(&[("fields", "user(permissionId)")])
            .header(AUTHORIZATION, token.bearer.clone());
        let permission_id =
            json::<About>(self.http.send(request, deadline, false).await?, META_LIMIT)
                .await?
                .user
                .and_then(|user| user.permission_id)
                .ok_or(DocError::Denied)?;
        if permission_id != self.config.expected_permission_id {
            return Err(DocError::OutOfScope);
        }
        let bearer = token.bearer.clone();
        *cached = Some(token);
        Ok(bearer)
    }

    async fn get(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
        deadline: Instant,
    ) -> std::result::Result<Response, Failure> {
        let url = at(&self.endpoints.drive, path);
        self.http.check(&url, false)?;
        let request = self
            .http
            .client
            .get(url)
            .query(query)
            .header(CACHE_CONTROL, "no-cache");
        let initial = self.authorization(deadline, None).await?;
        match self
            .http
            .send(
                request
                    .try_clone()
                    .ok_or(DocError::Invalid)?
                    .header(AUTHORIZATION, initial.clone()),
                deadline,
                false,
            )
            .await
        {
            Err(Failure::Auth) => {
                let fresh = self.authorization(deadline, Some(&initial)).await?;
                self.http
                    .send(request.header(AUTHORIZATION, fresh), deadline, false)
                    .await
            }
            result => result,
        }
    }

    async fn file(&self, id: &str, deadline: Instant) -> std::result::Result<File, Failure> {
        check_id(id)?;
        let response = self
            .get(
                &["files", id],
                &[("fields", FILE_FIELDS), ("supportsAllDrives", "true")],
                deadline,
            )
            .await?;
        let file: File = json(response, META_LIMIT).await?;
        if file.id != id || file.mime_type.is_empty() {
            return Err(DocError::Invalid.into());
        }
        Ok(file)
    }

    async fn root_file(&self, deadline: Instant) -> Result<Option<File>> {
        match self.file(self.config.root.id(), deadline).await {
            Ok(root)
                if !root.trashed
                    && root.mime_type == FOLDER
                    && self.config.root.contains(&root) =>
            {
                Ok(Some(root))
            }
            Ok(_) | Err(Failure::Missing) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn root_visible(&self, deadline: Instant) -> Result<bool> {
        Ok(self.root_file(deadline).await?.is_some())
    }

    /// Verify every live parent against the configured scope. Never follow a
    /// shortcut or issue a content request on the strength of a caller's ref.
    async fn path(&self, file: &File, deadline: Instant) -> Result<ScopePath> {
        if file.trashed || file.id == self.config.root.id() {
            return Ok(ScopePath::Absent);
        }
        if self.config.root.drive_id().is_some() && file.drive_id.is_none() {
            return Ok(ScopePath::Unrepresentable);
        }
        if !self.config.root.contains(file) {
            return Ok(ScopePath::Absent);
        }
        let mut names = vec![file.name.clone()];
        let mut parents = file.parents.clone();
        let mut seen = BTreeSet::from([file.id.clone()]);
        for _ in 0..100 {
            let parent = match parents.as_deref() {
                Some([parent]) => parent,
                Some([]) => return Ok(ScopePath::Absent),
                _ => return Ok(ScopePath::Unrepresentable),
            };
            if parent == self.config.root.id() {
                if !self.root_visible(deadline).await? {
                    return Ok(ScopePath::Absent);
                }
                names.reverse();
                if names.iter().any(|name| segment(name).is_err()) {
                    return Ok(ScopePath::Unrepresentable);
                }
                return Ok(match LogicalPath::new(names.join("/")) {
                    Ok(path) => ScopePath::Present(path),
                    Err(_) => ScopePath::Unrepresentable,
                });
            }
            if !seen.insert(parent.clone()) {
                return Ok(ScopePath::Unrepresentable);
            }
            let parent = match self.file(parent, deadline).await {
                Ok(parent) => parent,
                Err(Failure::Missing) => return Ok(ScopePath::Absent),
                Err(Failure::Source(DocError::Invalid)) => return Ok(ScopePath::Unrepresentable),
                Err(error) => return Err(error.into()),
            };
            if parent.trashed || parent.mime_type != FOLDER || !self.config.root.contains(&parent) {
                return Ok(ScopePath::Absent);
            }
            names.push(parent.name);
            parents = parent.parents;
        }
        Ok(ScopePath::Unrepresentable)
    }

    async fn principals(&self, id: &str, deadline: Instant) -> Result<Vec<ReadPrincipal>> {
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        let mut principals = Vec::new();
        let mut complete = true;
        let now = Utc::now();
        loop {
            let mut query = vec![
                ("fields", PERMISSION_FIELDS),
                ("supportsAllDrives", "true"),
                ("pageSize", "100"),
            ];
            if let Some(token) = cursor.as_deref() {
                query.push(("pageToken", token));
            }
            let response = self
                .get(&["files", id, "permissions"], &query, deadline)
                .await?;
            let page: PermissionPage = json(response, META_LIMIT).await?;
            for row in page.permissions {
                match serde_json::from_value::<Permission>(row)
                    .map_err(|_| DocError::Invalid)
                    .and_then(|permission| {
                        permission.principal(now, self.config.root.drive_id().is_some())
                    }) {
                    Ok(principal) => principals.extend(principal),
                    Err(reason) => {
                        complete = false;
                        tracing::warn!(
                            reason = reason.reason(),
                            skipped_permission_rows = 1_u64,
                            "Unusable Drive permission row"
                        );
                    }
                }
            }
            let Some(next) = page.next_page_token.filter(|token| !token.is_empty()) else {
                break;
            };
            if !seen.insert(next.clone()) || seen.len() > 100 {
                return Err(DocError::Invalid);
            }
            cursor = Some(next);
        }
        if !complete {
            // A subset could unexpectedly qualify for a Server class. An
            // empty grant set also lets Matrix retire any former mapping.
            return Ok(Vec::new());
        }
        principals.sort_unstable_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then_with(|| principal_order(&left.kind).cmp(&principal_order(&right.kind)))
        });
        principals.dedup();
        Ok(principals)
    }

    fn make_ref(&self, file: &File, path: LogicalPath) -> Result<DocumentRef> {
        let export = export_type(&file.mime_type)?;
        let version = file.version()?;
        let source_size = file.size()?;
        if export.is_some() && source_size.is_some_and(|size| size > EXPORT_LIMIT) {
            return Err(DocError::TooLarge);
        }
        let size = if export.is_some() { None } else { source_size };
        let modified_at = file.modified_time.ok_or(DocError::Invalid)?;
        let item = DocumentRef {
            id: file.id.clone(),
            scope: self.scope.clone(),
            path,
            version,
            size,
            media_type: file.mime_type.clone(),
            modified_at,
            read_principals: Vec::new(),
            export_media_type: export.map(str::to_owned),
        };
        if let Some(provenance) = self.export_provenance(&item) {
            provenance.validate_for(&item)?;
        }
        Ok(item)
    }

    async fn fetch_inner(
        &self,
        item: &DocumentRef,
        limits: DocLimits,
        deadline: Instant,
    ) -> Result<FetchedDocument> {
        if item.scope != self.scope {
            return Err(DocError::OutOfScope);
        }
        if self.config.access == DriveAccess::MetadataOnly {
            return Err(DocError::Denied);
        }
        if item.version.is_empty() {
            return Err(DocError::Invalid);
        }
        if item.size.is_some_and(|size| size > limits.max_bytes) {
            return Err(DocError::TooLarge);
        }
        let file = self.file(&item.id, deadline).await?;
        verify_version(&item.version, &file.version()?)?;
        if self.path(&file, deadline).await?.require()? != item.path {
            return Err(DocError::Invalid);
        }
        if file.download_denied() {
            return Err(DocError::Denied);
        }
        let export = export_type(&file.mime_type)?;
        if item.media_type != file.mime_type || item.export_media_type.as_deref() != export {
            return Err(DocError::UnsupportedMedia);
        }
        if let Some(provenance) = self.export_provenance(item) {
            provenance.validate_for(item)?;
        }
        let content = if let Some(target) = export {
            if file.size()?.is_some_and(|size| size > EXPORT_LIMIT) {
                return Err(DocError::TooLarge);
            }
            let response = self
                .get(
                    &["files", &item.id, "export"],
                    &[("mimeType", target)],
                    deadline,
                )
                .await?;
            bytes(response, limits.max_bytes.min(EXPORT_LIMIT)).await?
        } else {
            if file.size()?.is_some_and(|size| size > limits.max_bytes) {
                return Err(DocError::TooLarge);
            }
            let response = self
                .get(
                    &["files", &item.id],
                    &[("alt", "media"), ("supportsAllDrives", "true")],
                    deadline,
                )
                .await?;
            let content = bytes(response, limits.max_bytes).await?;
            file.check_digest(&content)?;
            content
        };
        let after = self.file(&item.id, deadline).await?;
        let version = after.version()?;
        verify_version(&item.version, &version)?;
        if self.path(&after, deadline).await?.require()? != item.path {
            return Err(DocError::Invalid);
        }
        let fetched = FetchedDocument {
            bytes: content,
            version,
            media_type: export.map_or(file.mime_type, str::to_owned),
        };
        fetched.validate(item, limits.max_bytes)?;
        Ok(fetched)
    }

    /// Fetch a document and return explicit provenance for successful native
    /// exports. The standard trait also carries these values on its reference.
    pub async fn fetch_with_provenance(
        &self,
        item: &DocumentRef,
        limits: DocLimits,
    ) -> Result<(FetchedDocument, Option<DriveExportProvenance>)> {
        let deadline = deadline(limits)?;
        let fetched = tokio::time::timeout_at(deadline, self.fetch_inner(item, limits, deadline))
            .await
            .map_err(|_| DocError::Unavailable)??;
        let provenance = self
            .export_provenance(item)
            .map(|provenance| DriveExportProvenance {
                file_id: provenance.source_item_id,
                version: provenance.source_version,
                source_media_type: provenance.source_media_type,
                media_type: provenance.export_media_type,
            });
        Ok((fetched, provenance))
    }

    fn export_provenance(&self, item: &DocumentRef) -> Option<DocumentProvenance> {
        let export_media_type = item.export_media_type.clone()?;
        Some(DocumentProvenance {
            source_item_id: item.id.clone(),
            source_version: item.version.clone(),
            source_media_type: item.media_type.clone(),
            export_media_type,
            exporter_version: self.connector_version().into(),
            attributes: Default::default(),
        })
    }

    fn attribute_exports(&self, listing: DocumentListing) -> DocumentListingWithProvenance {
        let provenance = listing
            .page
            .changes
            .iter()
            .enumerate()
            .filter_map(|(index, change)| {
                let item = match change {
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item } => item,
                    DocChange::Delete { .. } => return None,
                };
                self.export_provenance(item)
                    .map(|provenance| (index, provenance))
            })
            .collect();
        DocumentListingWithProvenance {
            listing,
            provenance,
        }
    }

    async fn read_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<(DocumentListing, Option<String>)> {
        let deadline = deadline(limits)?;
        tokio::time::timeout_at(
            deadline,
            self.advance_with_pass(cursor, limits.max_items, deadline, Utc::now(), known),
        )
        .await
        .map_err(|_| DocError::Unavailable)?
    }
}

fn scope_component(id: &str) -> String {
    id.replace('%', "%25").replace(':', "%3A")
}

fn deadline(limits: DocLimits) -> Result<Instant> {
    Instant::now()
        .checked_add(limits.timeout)
        .ok_or(DocError::Invalid)
}

fn principal_order(kind: &munarium_matrix_docsource::PrincipalKind) -> u8 {
    use munarium_matrix_docsource::PrincipalKind::*;
    match kind {
        User => 0,
        Group => 1,
        Link => 2,
        Anyone => 3,
    }
}

fn segment(name: &str) -> Result<&str> {
    if name.contains('/') {
        return Err(DocError::Invalid);
    }
    LogicalPath::new(name)?;
    Ok(name)
}

#[async_trait]
impl DocumentSource for GoogleDrive {
    fn kind(&self) -> &'static str {
        "gdrive"
    }

    fn connector_version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FullEnumeration,
            acl_support: AclSupport::Inherited,
            native_export: self.config.access == DriveAccess::Content,
            version_pinning: self.config.access == DriveAccess::Content,
        }
    }

    async fn probe(&self) -> Result<DocPosture> {
        let deadline = Instant::now() + std::time::Duration::from_secs(15);
        let root = tokio::time::timeout_at(deadline, self.root_file(deadline))
            .await
            .map_err(|_| DocError::Unavailable)??
            .ok_or(DocError::OutOfScope)?;
        if root.listing_denied() {
            return Err(DocError::Denied);
        }
        Ok(DocPosture {
            identity: self.config.expected_permission_id.clone(),
            granted_scopes: vec![self.config.access.scope().to_owned()],
            read_only_proven: true,
            warning: None,
        })
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        let (listing, _) = self.read_page(cursor, limits, None).await?;
        Ok(listing.page)
    }

    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        let (listing, _) = self.read_page(cursor, limits, Some(known)).await?;
        Ok(listing)
    }

    async fn list_page_with_provenance(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListingWithProvenance> {
        let (listing, _) = self.read_page(cursor, limits, Some(known)).await?;
        Ok(self.attribute_exports(listing))
    }

    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        let (listing, superseded) = self.read_page(cursor, limits, Some(known)).await?;
        let page = DocumentSyncPage::from(self.attribute_exports(listing));
        Ok(match superseded {
            Some(pass_id) => page.superseding(pass_id),
            None => page,
        })
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        let (fetched, provenance) = self.fetch_with_provenance(item, limits).await?;
        if let Some(provenance) = provenance {
            tracing::info!(
                source_item_id = %provenance.file_id,
                source_version = %provenance.version,
                source_media_type = %provenance.source_media_type,
                export_media_type = %provenance.media_type,
                "Verified Drive native export"
            );
        }
        Ok(fetched)
    }
}

#[cfg(test)]
mod tests;
