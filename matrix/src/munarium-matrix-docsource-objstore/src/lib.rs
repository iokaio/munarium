// SPDX-License-Identifier: Apache-2.0
//! Read-only, version-pinned document reads from one object-store prefix.

#![forbid(unsafe_code)]

mod auth;
#[cfg(test)]
mod tests;
mod wire;

use std::{collections::BTreeSet, future::Future, sync::Arc, time::Duration};

use async_trait::async_trait;
use futures_util::StreamExt;
use munarium_matrix_docsource::{
    principal_digest, verify_version, AclSupport, ChangeDetection, ChangePage, Cursor,
    DocCapabilities, DocChange, DocError, DocLimits, DocPosture, DocSkip, DocumentListing,
    DocumentRef, DocumentSource, EnumerationPass, FetchedDocument, KnownDocumentLookup,
    LogicalPath, Result,
};
use munarium_matrix_types::{document_sources::DocumentConnector, DocumentSourceDoc};
use object_store::{
    aws::AmazonS3Builder,
    azure::MicrosoftAzureBuilder,
    gcp::GoogleCloudStorageBuilder,
    list::{PaginatedListOptions, PaginatedListStore},
    path::Path,
    Attribute, GetOptions, GetResult, ObjectStore, RetryConfig,
};
use reqwest::Url;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

pub use auth::GcsAuth;
use auth::{AwsIdentity, AzureToken, Credentials, GoogleToken};
use wire::{
    within_timeout, AuthRoute, Failure, ListRequest, ListedObject, ListedPage, PinnedMeta, Wire,
};

const MAX_PAGE_SIZE: usize = 1000;
const CURSOR_SCHEMA: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    AzBlob,
    S3,
    Gcs,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::AzBlob => "azblob",
            Self::S3 => "s3",
            Self::Gcs => "gcs",
        }
    }
}

/// One provider-owned container or bucket.
pub enum Store {
    Azure { account: String, container: String },
    S3 { bucket: String, region: String },
    Gcs { bucket: String, auth: GcsAuth },
}

pub struct Config {
    pub store: Store,
    /// Canonical Matrix tenant and source identity supplied by the caller.
    pub source_namespace: String,
    /// A directory prefix. An empty value means the entire bucket or container.
    pub prefix: String,
    pub allow_hosts: Vec<String>,
    /// Operator-approved Matrix authorization class for the entire prefix.
    pub authorization_class: String,
}

impl Config {
    /// Read the object-store settings and bind them to the selected upload class.
    pub fn from_asset(asset: &DocumentSourceDoc) -> Result<Self> {
        let spec = &asset.spec;
        let class = spec
            .source_class
            .as_ref()
            .filter(|class| spec.server_targets.contains_key(*class) && spec.acl_mapping.is_empty())
            .ok_or(DocError::Invalid)?;
        let settings = &spec.connection.settings;
        let allowed_settings: &[&str] = match spec.connector {
            DocumentConnector::Azblob => &["account", "container"],
            DocumentConnector::S3 => &["bucket", "region"],
            DocumentConnector::Gcs => &["bucket", "audience"],
            _ => return Err(DocError::Invalid),
        };
        if settings
            .keys()
            .any(|key| !allowed_settings.contains(&key.as_str()))
        {
            return Err(DocError::Invalid);
        }
        let credentials = &spec.connection.credential_refs;
        if credentials.keys().any(|key| {
            spec.connector != DocumentConnector::Gcs
                || !matches!(key.as_str(), "serviceAccount" | "subjectToken")
        }) {
            return Err(DocError::Invalid);
        }
        let required = |key| settings.get(key).cloned().ok_or(DocError::Invalid);
        let store = match spec.connector {
            DocumentConnector::Azblob => Store::Azure {
                account: required("account")?,
                container: required("container")?,
            },
            DocumentConnector::S3 => Store::S3 {
                bucket: required("bucket")?,
                region: required("region")?,
            },
            DocumentConnector::Gcs => {
                let auth = match (
                    credentials.get("serviceAccount"),
                    settings.get("audience"),
                    credentials.get("subjectToken"),
                ) {
                    (Some(key), None, None) => GcsAuth::ServiceAccount {
                        credential_ref: key.clone(),
                    },
                    (None, Some(audience), Some(token)) => GcsAuth::WorkloadIdentity {
                        audience: audience.clone(),
                        subject_token_file: token
                            .strip_prefix("file:")
                            .ok_or(DocError::Invalid)?
                            .into(),
                    },
                    (None, None, None) => GcsAuth::Metadata,
                    _ => return Err(DocError::Invalid),
                };
                Store::Gcs {
                    bucket: required("bucket")?,
                    auth,
                }
            }
            _ => return Err(DocError::Invalid),
        };
        Ok(Self {
            store,
            source_namespace: format!("asset:{}", asset.metadata.name),
            prefix: spec.scope.path_prefix.clone().unwrap_or_default(),
            allow_hosts: spec.egress.allow_hosts.clone(),
            authorization_class: class.clone(),
        })
    }

    /// Derive a scope ID from the checked endpoint, namespace, prefix and class.
    pub fn scope_id(&self) -> Result<String> {
        let (kind, data) = match &self.store {
            Store::Azure { account, container } => {
                (Kind::AzBlob, azure_endpoint(account, container)?.1)
            }
            Store::S3 { bucket, region } => (Kind::S3, s3_endpoint(bucket, region)?.1),
            Store::Gcs { bucket, .. } => (Kind::Gcs, gcs_endpoint(bucket)?),
        };
        scope_id(
            kind,
            &data,
            &self.source_namespace,
            &normalize_prefix(&self.prefix)?,
            &self.authorization_class,
        )
    }
}

trait CloudStore: ObjectStore + PaginatedListStore {}
impl<T: ObjectStore + PaginatedListStore> CloudStore for T {}
type OpenStore = dyn Fn(Wire) -> object_store::Result<Arc<dyn CloudStore>> + Send + Sync;

pub struct ObjectDocumentSource {
    kind: Kind,
    scope: String,
    prefix: String,
    path_base: String,
    authorization_class: String,
    wire: Wire,
    open_store: Box<OpenStore>,
    store: Mutex<Arc<dyn CloudStore>>,
}

impl std::fmt::Debug for ObjectDocumentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectDocumentSource")
            .field("kind", &self.kind.name())
            .finish_non_exhaustive()
    }
}

impl ObjectDocumentSource {
    pub fn from_asset(asset: &DocumentSourceDoc) -> Result<Self> {
        let config = Config::from_asset(asset)?;
        if config.scope_id()? != asset.spec.scope.id {
            return Err(DocError::OutOfScope);
        }
        Self::new(config)?.bind_asset(asset)
    }

    fn bind_asset(mut self, asset: &DocumentSourceDoc) -> Result<Self> {
        if self.scope != asset.spec.scope.id
            || Some(self.authorization_class()) != asset.spec.source_class.as_deref()
        {
            return Err(DocError::OutOfScope);
        }
        // Asset path filters and worker checks are relative to the bucket.
        self.path_base.clear();
        Ok(self)
    }

    pub fn new(config: Config) -> Result<Self> {
        let Config {
            store,
            source_namespace,
            prefix,
            allow_hosts,
            authorization_class,
        } = config;
        let retry = RetryConfig {
            max_retries: 0,
            ..Default::default()
        };
        let (kind, data, auth, open_store): (_, _, _, Box<OpenStore>) = match store {
            Store::Azure { account, container } => {
                let (endpoint, data) = azure_endpoint(&account, &container)?;
                let builder = MicrosoftAzureBuilder::new()
                    .with_account(account)
                    .with_container_name(container)
                    .with_endpoint(endpoint)
                    .with_retry(retry);
                let tokens = AzureToken::from_env()?;
                (
                    Kind::AzBlob,
                    data,
                    tokens.route(),
                    Box::new(move |wire| {
                        let credentials = Credentials::new(wire.clone(), tokens.clone());
                        Ok(Arc::new(
                            builder
                                .clone()
                                .with_http_connector(wire)
                                .with_credentials(credentials)
                                .build()?,
                        ))
                    }),
                )
            }
            Store::S3 { bucket, region } => {
                let (endpoint, data, virtual_hosted) = s3_endpoint(&bucket, &region)?;
                let builder = AmazonS3Builder::new()
                    .with_bucket_name(bucket)
                    .with_region(&region)
                    .with_endpoint(endpoint)
                    .with_virtual_hosted_style_request(virtual_hosted)
                    .with_retry(retry);
                let auth = AwsIdentity::from_env(&region)?;
                (
                    Kind::S3,
                    data,
                    auth.route(),
                    Box::new(move |wire| {
                        Ok(Arc::new(auth.configure(builder.clone(), wire).build()?))
                    }),
                )
            }
            Store::Gcs { bucket, auth } => {
                let endpoint = "https://storage.googleapis.com";
                let data = gcs_endpoint(&bucket)?;
                let tokens = GoogleToken::new(auth)?;
                let builder = GoogleCloudStorageBuilder::new()
                    .with_bucket_name(bucket)
                    .with_base_url(endpoint)
                    .with_retry(retry);
                (
                    Kind::Gcs,
                    data,
                    tokens.route(),
                    Box::new(move |wire| {
                        let credentials = Credentials::new(wire.clone(), tokens.clone());
                        Ok(Arc::new(
                            builder
                                .clone()
                                .with_http_connector(wire)
                                .with_credentials(credentials)
                                .build()?,
                        ))
                    }),
                )
            }
        };
        Self::open(
            kind,
            data,
            auth,
            source_namespace,
            prefix,
            allow_hosts,
            authorization_class,
            open_store,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        kind: Kind,
        data: Url,
        auth: AuthRoute,
        source_namespace: String,
        prefix: String,
        allow_hosts: Vec<String>,
        authorization_class: String,
        open_store: Box<OpenStore>,
    ) -> Result<Self> {
        let prefix = normalize_prefix(&prefix)?;
        let scope = scope_id(
            kind,
            &data,
            &source_namespace,
            &prefix,
            &authorization_class,
        )?;
        let wire = Wire::new(kind, data, auth, allow_hosts)?;
        let store = open_store(wire.clone()).map_err(|_| DocError::Invalid)?;
        Ok(Self {
            kind,
            scope,
            path_base: prefix.clone(),
            prefix,
            authorization_class,
            wire,
            open_store,
            store: Mutex::new(store),
        })
    }

    /// Apply this class to every document emitted by this source.
    pub fn authorization_class(&self) -> &str {
        &self.authorization_class
    }

    async fn read<T, F>(
        &self,
        operation: impl Fn(Arc<dyn CloudStore>) -> F,
    ) -> std::result::Result<T, Failure>
    where
        F: Future<Output = object_store::Result<T>>,
    {
        self.wire.check_data()?;
        let store = self.store.lock().await.clone();
        match operation(store.clone()).await.map_err(Failure::from_store) {
            Err(Failure::Unauthorized | Failure::RefreshThenInvalid) => {
                let refreshed = {
                    let mut current = self.store.lock().await;
                    if Arc::ptr_eq(&current, &store) {
                        *current =
                            (self.open_store)(self.wire.clone()).map_err(|_| DocError::Invalid)?;
                    }
                    current.clone()
                };
                operation(refreshed).await.map_err(Failure::from_store)
            }
            result => result,
        }
    }

    async fn get(
        &self,
        key: &Path,
        etag: Option<&str>,
        meta: PinnedMeta,
        head: bool,
    ) -> Result<GetResult> {
        let result = self
            .read(|store| async move {
                let mut opts = GetOptions {
                    if_match: etag.map(str::to_owned),
                    head,
                    ..Default::default()
                };
                opts.extensions.insert(meta);
                store.get_opts(key, opts).await
            })
            .await;
        if matches!(result, Err(Failure::Missing)) {
            // HEAD has no error body. Check the store using the same scoped
            // listing and credential refresh as an ordinary pass.
            self.read(|store| async move {
                store
                    .list_paginated(Some(&self.prefix), self.list_options(None, 1))
                    .await
            })
            .await
            .map_err(Failure::document)?;
            return Err(DocError::VersionChanged);
        }
        result.map_err(Failure::document)
    }

    async fn reference(&self, listed: &ListedObject, path: LogicalPath) -> Result<DocumentRef> {
        let listed_version = if self.kind == Kind::Gcs {
            listed.generation.map(|generation| generation.to_string())
        } else {
            listed.etag.clone()
        };
        let (version, size, modified_at, media_type) =
            match (listed_version, listed.size, listed.modified) {
                (Some(version), Some(size), Some(modified))
                    if listed.media.is_some() || self.kind != Kind::AzBlob =>
                {
                    (
                        version,
                        size,
                        modified,
                        parse_media(listed.media.as_deref(), listed.encoding.as_deref())?,
                    )
                }
                (version, _, _) => {
                    let key = Path::parse(&listed.key).map_err(|_| DocError::Invalid)?;
                    let head = self
                        .get(
                            &key,
                            if listed.generation.is_some() {
                                None
                            } else {
                                listed.etag.as_deref()
                            },
                            PinnedMeta {
                                size: listed.size,
                                modified: listed.modified,
                                generation: listed.generation,
                            },
                            true,
                        )
                        .await?;
                    let observed = self.version(&head)?;
                    if let Some(version) = version {
                        verify_version(&version, &observed)?;
                    }
                    if listed.size.is_some_and(|size| size != head.meta.size) {
                        return Err(DocError::VersionChanged);
                    }
                    (
                        observed,
                        head.meta.size,
                        listed.modified.unwrap_or(head.meta.last_modified),
                        media_type(&head)?,
                    )
                }
            };
        Ok(DocumentRef {
            id: path.as_str().to_owned(),
            scope: self.scope.clone(),
            path,
            version,
            size: Some(size),
            media_type,
            modified_at,
            read_principals: Vec::new(),
            export_media_type: None,
        })
    }

    fn list_options(&self, page_token: Option<String>, max_keys: usize) -> PaginatedListOptions {
        let mut opts = PaginatedListOptions {
            max_keys: Some(max_keys),
            page_token,
            ..Default::default()
        };
        opts.extensions.insert(ListRequest(self.prefix.clone()));
        opts
    }

    fn version(&self, result: &GetResult) -> Result<String> {
        if self.kind == Kind::Gcs {
            Ok(generation(
                result
                    .meta
                    .version
                    .as_deref()
                    .ok_or(DocError::VersionChanged)?,
            )?
            .to_string())
        } else {
            etag(self.kind, result.meta.e_tag.as_deref())
        }
    }

    async fn scan(&self, mut position: CursorPosition, max_items: usize) -> Result<ChangePage> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        self.wire.check_data()?;
        let page = self
            .read(|store| {
                let opts = self.list_options(position.token.clone(), MAX_PAGE_SIZE.min(max_items));
                async move { store.list_paginated(Some(&self.prefix), opts).await }
            })
            .await
            .map_err(Failure::document)?;
        let next = page.page_token;
        if next
            .as_deref()
            .is_some_and(|next| next.is_empty() || Some(next) == position.token.as_deref())
        {
            return Err(DocError::Invalid);
        }
        let more = next.is_some();
        position.token = next;
        if !more {
            // The next sync opens a fresh pass from the prefix.
            position.pass_id = None;
        }
        let next_cursor = position.into_cursor()?;
        let listed = page
            .result
            .extensions
            .get::<ListedPage>()
            .ok_or(DocError::Invalid)?;
        if !page.result.objects.is_empty()
            || listed.items.len() + listed.skipped.len() > MAX_PAGE_SIZE.min(max_items)
            || !page.result.common_prefixes.is_empty()
        {
            return Err(DocError::Invalid);
        }
        let logical_prefix = self
            .prefix
            .strip_prefix(&self.path_base)
            .ok_or(DocError::Invalid)?;
        let mut page_keys = BTreeSet::new();
        let mut changes = Vec::new();
        let mut skipped = listed.skipped.clone();
        for skip in &mut skipped {
            if let Some(id) = &mut skip.id {
                id.insert_str(0, logical_prefix);
                if !page_keys.insert(id.clone()) {
                    return Err(DocError::Invalid);
                }
            }
        }
        for item in &listed.items {
            let rel = item
                .key
                .strip_prefix(&self.path_base)
                .ok_or(DocError::OutOfScope)?;
            if !page_keys.insert(rel.to_owned()) {
                return Err(DocError::Invalid);
            }
            let Ok(path) = logical_path(rel) else {
                skipped.push(DocSkip {
                    id: Some(rel.to_owned()),
                    reason: DocError::Invalid,
                });
                continue;
            };
            match self.reference(item, path).await {
                Ok(item) => changes.push(DocChange::Upsert { item }),
                Err(reason @ DocError::UnsupportedMedia) => {
                    skipped.push(DocSkip {
                        id: Some(rel.to_owned()),
                        reason,
                    });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(ChangePage {
            changes,
            skipped,
            next_cursor: Some(next_cursor),
            more,
        })
    }

    fn decode_position(&self, cursor: Option<&Cursor>) -> Result<CursorPosition> {
        let Some(cursor) = cursor else {
            return Ok(CursorPosition {
                schema: CURSOR_SCHEMA,
                scope: self.scope.clone(),
                token: None,
                pass_id: None,
            });
        };
        cursor.validate()?;
        let position: CursorPosition =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if position.scope != self.scope {
            return Err(DocError::OutOfScope);
        }
        if position.schema != CURSOR_SCHEMA
            || position.token.as_deref().is_some_and(str::is_empty)
            || position
                .pass_id
                .as_ref()
                .is_some_and(|id| id.is_empty() || id.len() > 256 || position.token.is_none())
        {
            return Err(DocError::Invalid);
        }
        Ok(position)
    }

    async fn enumerate(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        let mut position = self.decode_position(cursor)?;
        let first = position.pass_id.is_none();
        if first {
            // Older connector-only cursors could resume a listing without a
            // pass ID. Restart them rather than declaring a partial pass.
            position.token = None;
            let mut nonce = [0; 16];
            SystemRandom::new()
                .fill(&mut nonce)
                .map_err(|_| DocError::Unavailable)?;
            position.pass_id = Some(hex::encode(nonce));
        }
        let id = position.pass_id.clone().ok_or(DocError::Invalid)?;
        let mut page = self.scan(position, max_items).await?;
        let mut seen = Vec::new();
        let mut changes = Vec::new();
        for change in std::mem::take(&mut page.changes) {
            let DocChange::Upsert { item } = change else {
                return Err(DocError::Invalid);
            };
            let digest = principal_digest(&item.read_principals);
            if known.lookup(&item.id).await?.is_some_and(|previous| {
                previous.version == item.version
                    && previous.path == item.path
                    && previous.principal_digest.as_deref() == Some(digest.as_str())
            }) {
                seen.push(item.id);
            } else {
                changes.push(DocChange::Upsert { item });
            }
        }
        page.changes = changes;
        let listing = DocumentListing {
            enumeration: Some(EnumerationPass {
                id,
                scope: self.scope.clone(),
                first,
                complete: !page.more,
                seen,
            }),
            page,
        };
        listing.validate(cursor, max_items)?;
        Ok(listing)
    }

    async fn fetch_pinned(&self, item: &DocumentRef, max_bytes: u64) -> Result<FetchedDocument> {
        if item.scope != self.scope || item.id != item.path.as_str() {
            return Err(DocError::OutOfScope);
        }
        if item.export_media_type.is_some() {
            return Err(DocError::UnsupportedMedia);
        }
        let (etag, generation) = if self.kind == Kind::Gcs {
            (None, Some(generation(&item.version)?))
        } else {
            let version = etag(self.kind, Some(&item.version))?;
            verify_version(&item.version, &version)?;
            (Some(version), None)
        };
        let size = item.size.ok_or(DocError::Invalid)?;
        if size > max_bytes {
            return Err(DocError::TooLarge);
        }
        logical_path(item.path.as_str())?;
        let key = format!("{}{}", self.path_base, item.path.as_str());
        if !key.starts_with(&self.prefix) || key == self.prefix {
            return Err(DocError::OutOfScope);
        }
        let key = Path::parse(key).map_err(|_| DocError::Invalid)?;
        let result = self
            .get(
                &key,
                etag.as_deref(),
                PinnedMeta {
                    size: Some(size),
                    modified: Some(item.modified_at),
                    generation,
                },
                false,
            )
            .await?;
        let version = self.version(&result)?;
        verify_version(&item.version, &version)?;
        let observed_media = media_type(&result)?;
        if item.media_type != OCTET_STREAM
            && result.attributes.get(&Attribute::ContentType).is_some()
            && observed_media != item.media_type
        {
            return Err(DocError::UnsupportedMedia);
        }
        if result.meta.size > max_bytes {
            return Err(DocError::TooLarge);
        }
        if result.meta.size != size || result.range != (0..size) {
            return Err(DocError::VersionChanged);
        }
        let mut stream = result.into_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| Failure::from_store(error).document())?;
            let len = bytes.len() as u64 + chunk.len() as u64;
            if len > max_bytes {
                return Err(DocError::TooLarge);
            }
            if len > size {
                return Err(DocError::VersionChanged);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != size {
            return Err(DocError::VersionChanged);
        }
        Ok(FetchedDocument {
            bytes,
            media_type: item.media_type.clone(),
            version,
        })
    }
}

#[async_trait]
impl DocumentSource for ObjectDocumentSource {
    fn kind(&self) -> &'static str {
        self.kind.name()
    }
    fn connector_version(&self) -> &'static str {
        "objstore@1"
    }

    fn capabilities(&self) -> DocCapabilities {
        DocCapabilities {
            change_detection: ChangeDetection::FullEnumeration,
            acl_support: AclSupport::None,
            native_export: false,
            version_pinning: true,
        }
    }

    fn stable_identity_across_renames(&self) -> bool {
        false
    }

    async fn probe(&self) -> Result<DocPosture> {
        let timeout = if self.kind == Kind::AzBlob { 70 } else { 10 };
        within_timeout(Duration::from_secs(timeout), async {
            self.read(|store| async move {
                let opts = self.list_options(None, 1);
                store.list_paginated(Some(&self.prefix), opts).await
            })
            .await
            .map_err(Failure::document)
        })
        .await?;
        Ok(DocPosture {
            identity: self.scope.clone(), granted_scopes: Vec::new(), read_only_proven: false,
            warning: Some("Listing succeeded. The connector cannot inspect the credential's effective cloud permissions.".to_owned()),
        })
    }

    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        let position = self.decode_position(cursor)?;
        let page = within_timeout(limits.timeout, self.scan(position, limits.max_items)).await?;
        page.validate(cursor, limits.max_items)?;
        Ok(page)
    }

    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        within_timeout(
            limits.timeout,
            self.enumerate(cursor, limits.max_items, known),
        )
        .await
    }

    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        within_timeout(limits.timeout, self.fetch_pinned(item, limits.max_bytes)).await
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CursorPosition {
    schema: u8,
    scope: String,
    token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pass_id: Option<String>,
}

impl CursorPosition {
    fn into_cursor(self) -> Result<Cursor> {
        Cursor::try_new(serde_json::to_string(&self).map_err(|_| DocError::Invalid)?)
    }
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

fn normalize_prefix(prefix: &str) -> Result<String> {
    if prefix.is_empty() {
        return Ok(String::new());
    }
    let raw = prefix.strip_suffix('/').unwrap_or(prefix);
    if raw == "evidence" {
        return Err(DocError::Invalid);
    }
    logical_path(raw)?;
    Ok(format!("{raw}/"))
}

fn scope_id(kind: Kind, data: &Url, namespace: &str, prefix: &str, class: &str) -> Result<String> {
    if namespace.trim().is_empty() || class.trim().is_empty() {
        return Err(DocError::Invalid);
    }
    let identity = serde_json::to_vec(&(kind.name(), data.as_str(), namespace, prefix, class))
        .map_err(|_| DocError::Invalid)?;
    Ok(format!(
        "{}:{}",
        kind.name(),
        hex::encode(Sha256::digest(identity))
    ))
}

fn azure_endpoint(account: &str, container: &str) -> Result<(String, Url)> {
    if !(3..=24).contains(&account.len()) || !account.bytes().all(name_byte) {
        return Err(DocError::Invalid);
    }
    validate_name(Kind::AzBlob, container)?;
    let endpoint = format!("https://{account}.blob.core.windows.net");
    let data = auth::url(&format!("{endpoint}/{container}"))?;
    Ok((endpoint, data))
}

fn gcs_endpoint(bucket: &str) -> Result<Url> {
    validate_name(Kind::Gcs, bucket)?;
    auth::url(&format!("https://storage.googleapis.com/{bucket}"))
}

fn s3_endpoint(bucket: &str, region: &str) -> Result<(String, Url, bool)> {
    validate_name(Kind::S3, bucket)?;
    if !ordinary_name(region, 63, b"-")
        || ["cn-", "us-gov-", "eusc-"]
            .iter()
            .any(|prefix| region.starts_with(prefix))
    {
        return Err(DocError::Invalid);
    }
    // The AWS wildcard certificate covers one bucket label.
    if bucket.contains('.') {
        let endpoint = format!("https://s3.{region}.amazonaws.com");
        let data = auth::url(&format!("{endpoint}/{bucket}"))?;
        Ok((endpoint, data, false))
    } else {
        let endpoint = format!("https://{bucket}.s3.{region}.amazonaws.com");
        let data = auth::url(&endpoint)?;
        Ok((endpoint, data, true))
    }
}

fn ordinary_name(name: &str, max_len: usize, punctuation: &[u8]) -> bool {
    (3..=max_len).contains(&name.len())
        && name.as_bytes().first().copied().is_some_and(name_byte)
        && name.as_bytes().last().copied().is_some_and(name_byte)
        && name
            .bytes()
            .all(|byte| name_byte(byte) || punctuation.contains(&byte))
}

fn validate_name(kind: Kind, name: &str) -> Result<()> {
    let valid = match kind {
        Kind::AzBlob => {
            matches!(name, "$root" | "$web" | "$logs")
                || ordinary_name(name, 63, b"-") && !name.contains("--")
        }
        Kind::S3 => {
            ordinary_name(name, 63, b".-")
                && !name.contains("..")
                && !is_ip_name(name)
                && !["xn--", "sthree-", "amzn-s3-demo-"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                && !["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
        Kind::Gcs => {
            ordinary_name(name, 222, b".-_")
                && name
                    .split('.')
                    .all(|label| !label.is_empty() && label.len() <= 63)
                && !is_ip_name(name)
                && !name.starts_with("goog")
                && !["google", "g00gle", "go0gle", "g0ogle"]
                    .iter()
                    .any(|word| name.contains(word))
        }
    };
    if !valid {
        return Err(DocError::Invalid);
    }
    Ok(())
}

fn is_ip_name(name: &str) -> bool {
    let mut labels = name.split('.');
    labels.clone().count() == 4 && labels.all(|label| label.parse::<u8>().is_ok())
}

fn logical_path(path: &str) -> Result<LogicalPath> {
    if path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            part.eq_ignore_ascii_case("%2e")
                || part.eq_ignore_ascii_case("%2e%2e")
                || part.eq_ignore_ascii_case(".%2e")
                || part.eq_ignore_ascii_case("%2e.")
        })
    {
        return Err(DocError::Invalid);
    }
    LogicalPath::new(path)
}

fn etag(kind: Kind, value: Option<&str>) -> Result<String> {
    let value = value.ok_or(DocError::VersionChanged)?;
    let inner = match value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        Some(inner) => inner,
        None if kind == Kind::AzBlob && value.starts_with("0x") => value,
        None => return Err(DocError::VersionChanged),
    };
    if inner.is_empty()
        || !inner
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"')
    {
        return Err(DocError::VersionChanged);
    }
    Ok(format!("\"{inner}\""))
}

fn generation(value: &str) -> Result<u64> {
    value
        .parse::<u64>()
        .ok()
        .filter(|generation| *generation > 0 && generation.to_string() == value)
        .ok_or(DocError::VersionChanged)
}

const OCTET_STREAM: &str = "application/octet-stream";

fn media_type(result: &GetResult) -> Result<String> {
    parse_media(
        result
            .attributes
            .get(&Attribute::ContentType)
            .map(AsRef::as_ref),
        result
            .attributes
            .get(&Attribute::ContentEncoding)
            .map(AsRef::as_ref),
    )
}

fn parse_media(declared: Option<&str>, encoding: Option<&str>) -> Result<String> {
    if encoding.is_some_and(|value| !value.eq_ignore_ascii_case("identity")) {
        return Err(DocError::UnsupportedMedia);
    }
    let declared = declared.unwrap_or(OCTET_STREAM);
    let mime: mime::Mime = declared.parse().map_err(|_| DocError::UnsupportedMedia)?;
    if mime.type_() == mime::STAR || mime.subtype() == mime::STAR {
        return Err(DocError::UnsupportedMedia);
    }
    Ok(mime.essence_str().to_owned())
}
