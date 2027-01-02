// SPDX-License-Identifier: Apache-2.0
//! Read-only connectors for versioned bytes, paths, and source access grants.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, fmt, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use munarium_matrix_core::secret_shape::{carries_userinfo, normalize_key, sensitive_key};
use munarium_matrix_core::Refusal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static THROTTLES: AtomicU64 = AtomicU64::new(0);

/// Count a classified source response before making a retry decision.
pub fn record_throttle() {
    THROTTLES.fetch_add(1, Relaxed);
}

/// A Retry-After hint alone does not classify a transient response
/// as a source throttle. Credential requests are outside the metric.
pub fn record_http_status(source: bool, status: u16) {
    if source && status == 429 {
        record_throttle();
    }
}

pub fn source_throttles() -> u64 {
    THROTTLES.load(Relaxed)
}

pub mod http;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;

pub type Result<T> = std::result::Result<T, DocError>;

/// Maximum size of the opaque cursor in UTF-8 bytes before serialization.
pub const MAX_CURSOR_BYTES: usize = 64 * 1024;

/// Maximum throttle delay Matrix reports to a caller or scheduler.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeDetection {
    /// Incremental feed with deletions. An authoritative enumeration can
    /// establish the baseline or replace an expired feed position.
    FeedWithDeletions,
    /// Only compare sets after an authoritative, uninterrupted enumeration.
    FullEnumeration,
    /// No deletion detection, even if incremental upserts are available.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AclSupport {
    None,
    PerItem,
    Inherited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocCapabilities {
    pub change_detection: ChangeDetection,
    pub acl_support: AclSupport,
    pub native_export: bool,
    pub version_pinning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocPosture {
    pub identity: String,
    pub granted_scopes: Vec<String>,
    pub read_only_proven: bool,
    /// Safe diagnostic, required when `read_only_proven` is false.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocLimits {
    pub max_items: usize,
    pub max_bytes: u64,
    pub timeout: Duration,
}

/// A Server-compatible relative source path. Every construction path validates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LogicalPath(String);

impl LogicalPath {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        Self::try_from(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LogicalPath {
    type Error = DocError;

    fn try_from(path: String) -> Result<Self> {
        let drive = path
            .as_bytes()
            .get(..2)
            .is_some_and(|prefix| prefix[0].is_ascii_alphabetic() && prefix[1] == b':');
        if path.len() > 1024
            || path.contains(['\\', '\0'])
            || drive
            || path.starts_with("evidence/")
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(DocError::Invalid);
        }
        Ok(Self(path))
    }
}

impl From<LogicalPath> for String {
    fn from(path: LogicalPath) -> Self {
        path.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Group,
    Link,
    Anyone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadPrincipal {
    pub kind: PrincipalKind,
    /// Vendor-stable ID. Never a sharing URL or access secret.
    pub id: String,
}

/// A SHA-256 digest of a set of typed read principals. Ordering and duplicate
/// grants do not affect it. Use this helper when comparing a source ACL
/// with a digest supplied by the worker.
pub fn principal_digest(principals: &[ReadPrincipal]) -> String {
    let mut identities: Vec<_> = principals
        .iter()
        .map(|principal| {
            let kind = match principal.kind {
                PrincipalKind::User => 0,
                PrincipalKind::Group => 1,
                PrincipalKind::Link => 2,
                PrincipalKind::Anyone => 3,
            };
            (kind, principal.id.as_bytes())
        })
        .collect();
    identities.sort_unstable();
    identities.dedup();
    let mut digest = Sha256::new();
    digest.update(b"matrix-document-principals@1\0");
    for (kind, id) in identities {
        digest.update([kind]);
        digest.update((id.len() as u64).to_be_bytes());
        digest.update(id);
    }
    format!("sha256:{}", hex::encode(digest.finalize()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRef {
    /// Stable within the configured source. Key-based sources use a new ID
    /// when an item is stored under a different key.
    pub id: String,
    /// Canonical vendor scope ID that the connector independently verified.
    /// Bind identifiers and cursors to the tenant/site/account as applicable.
    pub scope: String,
    pub path: LogicalPath,
    pub version: String,
    /// Native exports may have unknown length before fetch.
    pub size: Option<u64>,
    pub media_type: String,
    pub modified_at: DateTime<Utc>,
    /// Empty means no proved readable principals. Never assume public access.
    pub read_principals: Vec<ReadPrincipal>,
    pub export_media_type: Option<String>,
}

impl DocumentRef {
    pub fn fetch_media_type(&self) -> &str {
        self.export_media_type
            .as_deref()
            .unwrap_or(&self.media_type)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocChange {
    Upsert {
        item: DocumentRef,
    },
    Delete {
        id: String,
        scope: String,
    },
    /// The item carries the complete post-change set of known read grants.
    AccessChanged {
        item: DocumentRef,
    },
    Moved {
        item: DocumentRef,
        old_path: LogicalPath,
    },
}

/// Connector-owned position. Persist it intact and bind it to the source
/// configuration. It may contain opaque vendor pagination state, never a
/// bearer token, signed download URL or other credential. Keep it at or
/// below [`MAX_CURSOR_BYTES`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(String);

impl Cursor {
    /// Existing infallible constructor. Matrix validates the cursor at the
    /// listing boundary. Use [`Self::try_new`] to refuse oversized values early.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn try_new(value: impl Into<String>) -> Result<Self> {
        let cursor = Self::new(value);
        cursor.validate()?;
        Ok(cursor)
    }

    pub fn validate(&self) -> Result<()> {
        if self.0.len() > MAX_CURSOR_BYTES {
            return Err(DocError::TooLarge);
        }
        Ok(())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cursor([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSkip {
    /// Supply the stable ID when known so coverage can account for the item.
    pub id: Option<String>,
    pub reason: DocError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangePage {
    pub changes: Vec<DocChange>,
    pub skipped: Vec<DocSkip>,
    /// Durable resume point after applying the entire page, even when `more`
    /// is false. It can be absent only after a terminal, restartable snapshot.
    pub next_cursor: Option<Cursor>,
    pub more: bool,
}

impl ChangePage {
    pub fn validate(&self, previous: Option<&Cursor>, max_items: usize) -> Result<()> {
        for cursor in previous.into_iter().chain(self.next_cursor.as_ref()) {
            cursor.validate()?;
        }
        if self.changes.len().saturating_add(self.skipped.len()) > max_items
            || (self.more && (self.next_cursor.is_none() || self.next_cursor.as_ref() == previous))
        {
            return Err(DocError::Invalid);
        }
        Ok(())
    }
}

/// A page with optional metadata for worker-managed full enumeration.
/// Legacy connector pages convert with no enumeration metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentListing {
    pub page: ChangePage,
    pub enumeration: Option<EnumerationPass>,
}

impl From<ChangePage> for DocumentListing {
    fn from(page: ChangePage) -> Self {
        Self {
            page,
            enumeration: None,
        }
    }
}

pub const MAX_PROVENANCE_FIELDS: usize = 16;
pub const MAX_PROVENANCE_FIELD_BYTES: usize = 256;
const MAX_PROVENANCE_JSON_BYTES: usize = 8 * 1024;

/// Provenance supplied by the connector for derived document bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentProvenance {
    pub source_item_id: String,
    pub source_version: String,
    pub source_media_type: String,
    pub export_media_type: String,
    pub exporter_version: String,
    /// Bounded, non-secret exporter details.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
}

impl fmt::Debug for DocumentProvenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DocumentProvenance([redacted])")
    }
}

fn unsafe_provenance_field(field: &str) -> bool {
    let value = field.trim();
    if field.chars().any(char::is_control)
        || value
            .split_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("bearer"))
        || ["eyJ", "sk-", "xox"]
            .iter()
            .any(|prefix| value.starts_with(prefix))
        || value.contains("-----BEGIN ")
        || value.contains("BEGIN PRIVATE KEY")
        || value.to_ascii_lowercase().contains("password=")
        || carries_userinfo(value)
    {
        return true;
    }
    if (value.starts_with('/') || value.contains("://")) && value.contains(['?', '#']) {
        return true;
    }
    if value
        .strip_prefix("//")
        .and_then(|rest| rest.split('/').next())
        .is_some_and(|authority| authority.contains('@'))
    {
        return true;
    }
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
    })
}

impl DocumentProvenance {
    pub fn validate_for(&self, item: &DocumentRef) -> Result<()> {
        let required = [
            self.source_item_id.as_str(),
            self.source_version.as_str(),
            self.source_media_type.as_str(),
            self.export_media_type.as_str(),
            self.exporter_version.as_str(),
        ];
        let fields = || {
            required.into_iter().chain(
                self.attributes
                    .iter()
                    .flat_map(|(key, value)| [key.as_str(), value.as_str()]),
            )
        };
        if self.attributes.len() > MAX_PROVENANCE_FIELDS
            || fields().any(|field| field.len() > MAX_PROVENANCE_FIELD_BYTES)
        {
            return Err(DocError::TooLarge);
        }
        if required.contains(&"")
            || self.attributes.contains_key("")
            || self
                .attributes
                .keys()
                .any(|key| sensitive_key(&normalize_key(key)))
            || fields().any(unsafe_provenance_field)
            || self.source_item_id != item.id
            || self.source_version != item.version
            || self.source_media_type != item.media_type
            || self.export_media_type != item.fetch_media_type()
        {
            return Err(DocError::Invalid);
        }
        let json = serde_json::to_vec(self).map_err(|_| DocError::Invalid)?;
        if json.len() > MAX_PROVENANCE_JSON_BYTES {
            return Err(DocError::TooLarge);
        }
        Ok(())
    }
}

/// An ordinary listing with optional provenance keyed by the zero-based
/// index of an `Upsert`, `Moved`, or `AccessChanged` in `page.changes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentListingWithProvenance {
    pub listing: DocumentListing,
    pub provenance: BTreeMap<usize, DocumentProvenance>,
}

impl From<DocumentListing> for DocumentListingWithProvenance {
    fn from(listing: DocumentListing) -> Self {
        Self {
            listing,
            provenance: Default::default(),
        }
    }
}

impl DocumentListingWithProvenance {
    pub fn validate(&self, previous: Option<&Cursor>, max_items: usize) -> Result<()> {
        self.listing.validate(previous, max_items)?;
        for (&index, provenance) in &self.provenance {
            let item = match self.listing.page.changes.get(index) {
                Some(
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item },
                ) => item,
                _ => return Err(DocError::Invalid),
            };
            provenance.validate_for(item)?;
        }
        Ok(())
    }
}

/// A listing and its coordination instructions for the sync worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSyncPage {
    pub listing: DocumentListingWithProvenance,
    superseded_pass_id: Option<String>,
    skip_retirements: BTreeMap<usize, String>,
}

impl From<DocumentListingWithProvenance> for DocumentSyncPage {
    fn from(listing: DocumentListingWithProvenance) -> Self {
        Self {
            listing,
            superseded_pass_id: None,
            skip_retirements: BTreeMap::new(),
        }
    }
}

impl From<DocumentListing> for DocumentSyncPage {
    fn from(listing: DocumentListing) -> Self {
        DocumentListingWithProvenance::from(listing).into()
    }
}

impl DocumentSyncPage {
    /// Replace a still-active pass on the opening page of a new pass.
    pub fn superseding(mut self, pass_id: impl Into<String>) -> Self {
        self.superseded_pass_id = Some(pass_id.into());
        self
    }

    pub fn superseded_pass_id(&self) -> Option<&str> {
        self.superseded_pass_id.as_deref()
    }

    /// Retire the prior upload for a verified, present item that cannot be
    /// ingested. Index the existing `page.skipped` list and name the verified
    /// scope. The skip must name the stable source item ID.
    pub fn retiring_skip(mut self, skip_index: usize, scope: impl Into<String>) -> Self {
        self.skip_retirements.insert(skip_index, scope.into());
        self
    }

    pub fn skip_retirements(&self) -> &BTreeMap<usize, String> {
        &self.skip_retirements
    }

    pub fn validate(&self, previous: Option<&Cursor>, max_items: usize) -> Result<()> {
        self.listing.validate(previous, max_items)?;
        if let Some(id) = self.superseded_pass_id() {
            if id.is_empty()
                || id.len() > 256
                || !self
                    .listing
                    .listing
                    .enumeration
                    .as_ref()
                    .is_some_and(|pass| pass.first && pass.id != id)
            {
                return Err(DocError::Invalid);
            }
        }
        for (index, scope) in &self.skip_retirements {
            let skip = self
                .listing
                .listing
                .page
                .skipped
                .get(*index)
                .ok_or(DocError::Invalid)?;
            if scope.is_empty()
                || skip.id.as_deref().is_none_or(str::is_empty)
                || !matches!(
                    skip.reason,
                    DocError::Invalid
                        | DocError::UnsupportedMedia
                        | DocError::TooLarge
                        | DocError::Empty
                        | DocError::Temporary
                )
            {
                return Err(DocError::Invalid);
            }
        }
        Ok(())
    }
}

impl DocumentListing {
    pub fn validate(&self, previous: Option<&Cursor>, max_items: usize) -> Result<()> {
        self.page.validate(previous, max_items)?;
        if let Some(pass) = &self.enumeration {
            let total = self
                .page
                .changes
                .len()
                .saturating_add(self.page.skipped.len())
                .saturating_add(pass.seen.len());
            if pass.id.is_empty()
                || pass.id.len() > 256
                || pass.scope.is_empty()
                || (pass.complete && self.page.more)
                || total > max_items
                || pass.seen.iter().any(String::is_empty)
                || self
                    .page
                    .skipped
                    .iter()
                    .any(|skip| skip.id.as_deref().is_none_or(str::is_empty))
                || self
                    .page
                    .changes
                    .iter()
                    .any(|change| matches!(change, DocChange::Delete { .. }))
            {
                return Err(DocError::Invalid);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumerationPass {
    /// Opaque pass identifier (1–256 UTF-8 bytes), repeated across its pages.
    /// Keep it in connector paging state if needed on resume.
    pub id: String,
    /// Independently verified scope ID, matching the asset and its documents.
    pub scope: String,
    /// True only on the first page. To replace an active pass, use
    /// `DocumentSyncPage::superseding` with that pass's ID.
    pub first: bool,
    /// True only on the terminal page of an authoritative traversal, for
    /// which `ChangePage::more` must be false.
    pub complete: bool,
    /// Additional IDs observed on this page whose known state is unchanged.
    /// Changes and skips already count as observations. Every skip in an
    /// enumeration needs a stable ID, so it cannot be inferred as deleted.
    pub seen: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDocument {
    pub path: LogicalPath,
    pub version: String,
    /// Older checkpoints may have no digest. Emit the observed item in that
    /// case to let Matrix learn its grants before attempting to skip it.
    pub principal_digest: Option<String>,
}

/// Read-only lookup within the tenant, source asset version, and scope of
/// the current sync. Deleted and unknown items return `None`.
#[async_trait]
pub trait KnownDocumentLookup: Send {
    async fn lookup(&mut self, item_id: &str) -> Result<Option<KnownDocument>>;

    /// Metadata of a previously ingested folder item, when available.
    /// Connectors must read and hash the file when this information is absent.
    async fn folder_metadata(&mut self, _item_id: &str) -> Result<Option<(u64, DateTime<Utc>)>> {
        Ok(None)
    }

    /// Check whether an earlier committed page marked this present item as
    /// seen in the active enumeration pass. Returns false without an
    /// active pass or a matching mark. Track observations on the current
    /// page separately. Implementations without visit tracking return
    /// `Unavailable` so a connector cannot mistake an unknown mark for absence.
    async fn visited_in_active_pass(&mut self, _item_id: &str) -> Result<bool> {
        Err(DocError::Unavailable)
    }

    /// Resolve an exact logical path to a present item in the current source
    /// scope. Use this when a deletion notice contains a path without an ID.
    /// Implementations without path lookup return `Ok(None)`.
    async fn lookup_path(
        &mut self,
        _path: &LogicalPath,
    ) -> Result<Option<(String, KnownDocument)>> {
        Ok(None)
    }

    /// Check for a present item below the prefix in this source scope. An
    /// item at the prefix itself is not a descendant. The default is
    /// conservative so a path-only folder tombstone can trigger a re-baseline.
    async fn has_present_descendants(&mut self, _prefix: &LogicalPath) -> Result<bool> {
        Ok(true)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct FetchedDocument {
    pub bytes: Vec<u8>,
    pub media_type: String,
    /// The version actually served, proved with a conditional request or the
    /// response's version marker. A preflight read alone cannot prove this.
    pub version: String,
}

impl fmt::Debug for FetchedDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchedDocument")
            .field("byte_count", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl FetchedDocument {
    pub fn validate(&self, item: &DocumentRef, max_bytes: u64) -> Result<()> {
        if self.bytes.len() as u64 > max_bytes {
            return Err(DocError::TooLarge);
        }
        verify_version(&item.version, &self.version)?;
        if self.media_type != item.fetch_media_type() {
            return Err(DocError::UnsupportedMedia);
        }
        Ok(())
    }
}

pub fn verify_version(expected: &str, observed: &str) -> Result<()> {
    if expected.is_empty() || expected != observed {
        return Err(DocError::VersionChanged);
    }
    Ok(())
}

/// Closed reasons with fixed redacted diagnostics. Never embed a vendor
/// response, request URL, authorization header or dynamic error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DocError {
    #[error("document source denied the request")]
    Denied,
    #[error("the document source OAuth grant needs re-bootstrapping")]
    OAuthRebootstrapRequired,
    #[error("document source is throttling requests")]
    Throttled { retry_after: Duration },
    #[error("document source is temporarily unavailable")]
    Unavailable,
    #[error("invalid document source request or response")]
    Invalid,
    #[error("document exceeds its byte limit")]
    TooLarge,
    #[error("document source request is outside the configured scope")]
    OutOfScope,
    #[error("document media type is unsupported")]
    UnsupportedMedia,
    #[error("document is empty")]
    Empty,
    #[error("document is a temporary or partial file")]
    Temporary,
    #[error("the listed document version could not be pinned")]
    VersionChanged,
}

impl DocError {
    fn cap_retry_after(self) -> Self {
        match self {
            Self::Throttled { retry_after } => Self::Throttled {
                retry_after: retry_after.min(MAX_RETRY_AFTER),
            },
            error => error,
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::OAuthRebootstrapRequired => "oauth_rebootstrap_required",
            Self::Throttled { .. } => "throttled",
            Self::Unavailable => "unavailable",
            Self::Invalid => "invalid",
            Self::TooLarge => "too_large",
            Self::OutOfScope => "out_of_scope",
            Self::UnsupportedMedia => "unsupported_media",
            Self::Empty => "empty",
            Self::Temporary => "temporary",
            Self::VersionChanged => "version_changed",
        }
    }

    pub fn to_refusal(self) -> Refusal {
        let message = self.to_string();
        match self.cap_retry_after() {
            Self::Denied | Self::OutOfScope | Self::OAuthRebootstrapRequired => {
                Refusal::policy_denied(message)
            }
            Self::Throttled { retry_after } => Refusal::source_unavailable(message)
                .with_retry_after(
                    retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0),
                ),
            Self::Unavailable => Refusal::source_unavailable(message),
            Self::Invalid => Refusal::invalid("invalid_asset", message),
            Self::TooLarge => Refusal::result_too_large(message),
            Self::UnsupportedMedia | Self::Empty | Self::Temporary => Refusal::not_covered(message),
            Self::VersionChanged => Refusal::source_stale(message),
        }
    }
}

#[async_trait]
pub trait DocumentSource: Send + Sync {
    fn kind(&self) -> &'static str;
    fn connector_version(&self) -> &'static str;
    fn capabilities(&self) -> DocCapabilities;

    /// Whether the same source item ID survives a rename. Defaults to true.
    /// A key-based connector overrides this to return false and reports the new key as
    /// an upsert, with removal of the old key coming from its feed or a
    /// completed enumeration.
    fn stable_identity_across_renames(&self) -> bool {
        true
    }

    /// Carry an item-level failure across a paged enumeration. Connectors
    /// that support partial pages override this for their own cursor format.
    fn incomplete_cursor(&self, _cursor: &Cursor) -> Result<Cursor> {
        Err(DocError::Invalid)
    }

    async fn probe(&self) -> Result<DocPosture>;

    /// Fail a partial page as a unit. Emit a deletion by set difference only
    /// after completing a full, authoritative scan of the same scope.
    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage>;

    /// Worker entry point. Override it to report full enumeration or consult
    /// prior item state. The default calls the existing method.
    async fn list_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        _known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListing> {
        if let Some(cursor) = cursor {
            cursor.validate()?;
        }
        let page = self.list_changes(cursor, limits).await?;
        page.validate(cursor, limits.max_items)?;
        Ok(page.into())
    }

    /// Worker entry point for listings with optional derived-content
    /// provenance. The default delegates to `list_page` with no provenance.
    async fn list_page_with_provenance(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentListingWithProvenance> {
        self.list_page(cursor, limits, known).await.map(Into::into)
    }

    /// List with optional worker coordination instructions. Legacy listing
    /// implementations are called through `list_page_with_provenance`.
    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        self.list_page_with_provenance(cursor, limits, known)
            .await
            .map(Into::into)
    }

    /// Enforce scope, version, media and byte ceilings before returning bytes.
    /// Check the complete stream, including when Content-Length is absent.
    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_refusals_cap_connector_supplied_throttle_delays() {
        let error = DocError::Throttled {
            retry_after: Duration::MAX,
        }
        .to_refusal();
        assert_eq!(error.retry_after_seconds, Some(MAX_RETRY_AFTER.as_secs()));
    }

    fn provenance_fixture() -> (DocumentRef, DocumentProvenance) {
        let item = DocumentRef {
            id: "document-1".into(),
            scope: "test-site".into(),
            path: LogicalPath::new("report.md").unwrap(),
            version: "rev-1".into(),
            size: None,
            media_type: "text/html".into(),
            modified_at: Utc::now(),
            read_principals: vec![],
            export_media_type: Some("text/markdown".into()),
        };
        let provenance = DocumentProvenance {
            source_item_id: item.id.clone(),
            source_version: item.version.clone(),
            source_media_type: item.media_type.clone(),
            export_media_type: item.fetch_media_type().into(),
            exporter_version: "exporter-1".into(),
            attributes: BTreeMap::new(),
        };
        (item, provenance)
    }

    #[test]
    fn provenance_is_bound_to_a_listed_document_and_limits_utf8_bytes() {
        let (item, mut provenance) = provenance_fixture();
        provenance.attributes = (0..MAX_PROVENANCE_FIELDS)
            .map(|n| (format!("key-{n}"), "é".repeat(128)))
            .collect();
        assert_eq!(provenance.validate_for(&item), Ok(()));
        provenance.attributes.insert("extra".into(), "value".into());
        assert_eq!(provenance.validate_for(&item), Err(DocError::TooLarge));
        provenance.attributes = BTreeMap::from([("é".repeat(129), "value".into())]);
        assert_eq!(provenance.validate_for(&item), Err(DocError::TooLarge));
        provenance.attributes = BTreeMap::from([("key".into(), "é".repeat(129))]);
        assert_eq!(provenance.validate_for(&item), Err(DocError::TooLarge));
        provenance.attributes.clear();
        let mut listing = DocumentListingWithProvenance {
            listing: ChangePage {
                changes: vec![DocChange::Upsert { item: item.clone() }],
                skipped: vec![],
                next_cursor: None,
                more: false,
            }
            .into(),
            provenance: BTreeMap::from([(0, provenance.clone())]),
        };
        assert_eq!(listing.validate(None, 1), Ok(()));
        listing.provenance = BTreeMap::from([(1, provenance.clone())]);
        assert_eq!(listing.validate(None, 1), Err(DocError::Invalid));
        provenance.source_version = "wrong-revision".into();
        listing.provenance = BTreeMap::from([(0, provenance)]);
        assert_eq!(listing.validate(None, 1), Err(DocError::Invalid));
    }

    fn check_provenance_attribute(key: &str, value: &str) -> Result<()> {
        let (item, mut provenance) = provenance_fixture();
        provenance.attributes.insert(key.into(), value.into());
        provenance.validate_for(&item)
    }

    macro_rules! rejects_provenance_attribute {
        ($name:ident, $key:expr, $value:expr) => {
            #[test]
            fn $name() {
                assert_eq!(
                    check_provenance_attribute($key, $value),
                    Err(DocError::Invalid)
                );
            }
        };
    }

    rejects_provenance_attribute!(
        provenance_refuses_url_query,
        "locator",
        "https://example.com/doc?view=1"
    );
    rejects_provenance_attribute!(
        provenance_refuses_url_fragment,
        "locator",
        "https://example.com/doc#part"
    );
    rejects_provenance_attribute!(
        provenance_refuses_url_userinfo,
        "locator",
        "https://fictional@example.com/doc"
    );
    rejects_provenance_attribute!(provenance_refuses_token_key, "Export-Token", "fixture");
    rejects_provenance_attribute!(provenance_refuses_secret_key, "SECRET", "fixture");
    rejects_provenance_attribute!(
        provenance_refuses_authorization_key,
        "AUTHORIZATION",
        "fixture"
    );
    rejects_provenance_attribute!(provenance_refuses_signature_key, "Signature", "fixture");
    rejects_provenance_attribute!(provenance_refuses_sas_key, "SaS", "fixture");
    rejects_provenance_attribute!(provenance_refuses_password_key, "Password", "fixture");
    rejects_provenance_attribute!(provenance_refuses_credential_key, "Credential", "fixture");
    rejects_provenance_attribute!(provenance_refuses_api_key, "API_Key", "fixture");
    rejects_provenance_attribute!(provenance_refuses_private_key, "Private-Key", "fixture");
    rejects_provenance_attribute!(
        provenance_refuses_bearer_value,
        "export",
        concat!("bEaReR", " fixture")
    );
    rejects_provenance_attribute!(
        provenance_refuses_jwt_value,
        "export",
        concat!("ey", "J", ".test")
    );
    rejects_provenance_attribute!(
        provenance_refuses_sk_value,
        "export",
        concat!("sk", "-fixture")
    );
    rejects_provenance_attribute!(
        provenance_refuses_xox_value,
        "export",
        concat!("xox", "p-fixture")
    );
    rejects_provenance_attribute!(
        provenance_refuses_pem_value,
        "export",
        concat!("-----", "BEGIN RSA PRIVATE KEY-----")
    );
    rejects_provenance_attribute!(
        provenance_refuses_control_value,
        "export",
        "fixture\u{0085}"
    );
    rejects_provenance_attribute!(provenance_refuses_control_key, "ex\tport", "fixture");

    #[test]
    fn provenance_rejects_secret_shaped_required_values() {
        let (mut item, mut provenance) = provenance_fixture();
        item.id = "https://example.com/doc?view=1".into();
        provenance.source_item_id = item.id.clone();
        assert_eq!(provenance.validate_for(&item), Err(DocError::Invalid));
    }

    #[test]
    fn provenance_accepts_plain_urls_and_opaque_punctuation() {
        assert_eq!(
            check_provenance_attribute("locator", "https://example.com/doc/@fixture"),
            Ok(())
        );
        assert_eq!(check_provenance_attribute("etag", "fixture?#"), Ok(()));
    }

    #[test]
    fn provenance_refuses_oversized_serialized_json() {
        let (item, mut provenance) = provenance_fixture();
        provenance.attributes = (0..MAX_PROVENANCE_FIELDS)
            .map(|n| {
                (
                    format!("detail-{n}"),
                    "\\".repeat(MAX_PROVENANCE_FIELD_BYTES),
                )
            })
            .collect();
        assert_eq!(provenance.validate_for(&item), Err(DocError::TooLarge));
    }

    fn sync_page() -> DocumentSyncPage {
        DocumentListing {
            page: ChangePage {
                changes: vec![],
                skipped: vec![DocSkip {
                    id: Some("doc-1".into()),
                    reason: DocError::UnsupportedMedia,
                }],
                next_cursor: None,
                more: false,
            },
            enumeration: None,
        }
        .into()
    }

    #[test]
    fn supersession_rejects_invalid_ids_and_pass_metadata() {
        let without_pass = sync_page();
        assert_eq!(
            without_pass
                .clone()
                .superseding("previous")
                .validate(None, 1),
            Err(DocError::Invalid)
        );
        let mut opening = without_pass;
        opening.listing.listing.enumeration = Some(EnumerationPass {
            id: "new".into(),
            scope: "scope".into(),
            first: true,
            complete: true,
            seen: vec![],
        });
        for id in ["", &"é".repeat(129), "new"] {
            assert_eq!(
                opening.clone().superseding(id).validate(None, 1),
                Err(DocError::Invalid)
            );
        }
        assert_eq!(
            opening.clone().superseding("previous").validate(None, 1),
            Ok(())
        );
        opening.listing.listing.enumeration.as_mut().unwrap().first = false;
        assert_eq!(
            opening.superseding("previous").validate(None, 1),
            Err(DocError::Invalid)
        );
    }

    #[test]
    fn retiring_skip_requires_a_valid_index_scope_id_and_reason() {
        let page = sync_page();
        assert_eq!(
            page.clone().retiring_skip(0, "scope").validate(None, 1),
            Ok(())
        );
        for (index, scope) in [(1, "scope"), (0, "")] {
            assert_eq!(
                page.clone().retiring_skip(index, scope).validate(None, 1),
                Err(DocError::Invalid)
            );
        }
        for id in [None, Some(String::new())] {
            let mut page = page.clone().retiring_skip(0, "scope");
            page.listing.listing.page.skipped[0].id = id;
            assert_eq!(page.validate(None, 1), Err(DocError::Invalid));
        }
        for reason in [DocError::Denied, DocError::Unavailable] {
            let mut page = page.clone().retiring_skip(0, "scope");
            page.listing.listing.page.skipped[0].reason = reason;
            assert_eq!(page.validate(None, 1), Err(DocError::Invalid));
        }
    }

    #[tokio::test]
    async fn existing_id_only_lookups_use_conservative_defaults() {
        struct IdOnly;

        #[async_trait]
        impl KnownDocumentLookup for IdOnly {
            async fn lookup(&mut self, _item_id: &str) -> Result<Option<KnownDocument>> {
                Ok(None)
            }
        }

        let path = LogicalPath::new("manuals/report.txt").unwrap();
        assert_eq!(
            IdOnly.visited_in_active_pass("item").await,
            Err(DocError::Unavailable)
        );
        assert_eq!(IdOnly.lookup_path(&path).await, Ok(None));
        assert_eq!(IdOnly.has_present_descendants(&path).await, Ok(true));
    }

    #[test]
    fn principal_digest_compares_a_set_of_typed_identities() {
        let user = ReadPrincipal {
            kind: PrincipalKind::User,
            id: "shared-id".into(),
        };
        let group = ReadPrincipal {
            kind: PrincipalKind::Group,
            id: user.id.clone(),
        };
        assert_eq!(
            principal_digest(&[user.clone(), group.clone()]),
            "sha256:6e08702cab7aea465a1d6105c0f14810ebae05c6198f89e698b343de5bea4c76"
        );
        assert_eq!(
            principal_digest(&[user.clone(), group.clone()]),
            principal_digest(&[group.clone(), user.clone(), group.clone()])
        );
        assert_ne!(principal_digest(&[user]), principal_digest(&[group]));
    }

    #[test]
    fn fetched_bytes_must_match_the_pinned_version_and_export_type() {
        let item = DocumentRef {
            id: "fictional-report".into(),
            scope: "test-site".into(),
            path: LogicalPath::new("report.doc").unwrap(),
            version: "v1".into(),
            size: None,
            media_type: "application/x-native".into(),
            modified_at: Utc::now(),
            read_principals: Vec::new(),
            export_media_type: Some("application/pdf".into()),
        };
        let mut fetched = FetchedDocument {
            bytes: vec![1, 2],
            media_type: "application/pdf".into(),
            version: "v2".into(),
        };
        assert_eq!(fetched.validate(&item, 2), Err(DocError::VersionChanged));
        fetched.version = item.version.clone();
        assert_eq!(fetched.validate(&item, 1), Err(DocError::TooLarge));
        fetched.media_type.clone_from(&item.media_type);
        assert_eq!(fetched.validate(&item, 2), Err(DocError::UnsupportedMedia));
        fetched.media_type = "application/pdf".into();
        assert!(fetched.validate(&item, 2).is_ok());
    }

    #[test]
    fn path_validation_also_runs_on_deserialization() {
        for path in [
            "",
            "/absolute",
            "a\\b",
            "a\0b",
            "C:relative",
            "c:/root",
            "a//b",
            "a/./b",
            "a/../b",
            "a/",
            "evidence/a",
        ] {
            assert_eq!(LogicalPath::new(path), Err(DocError::Invalid));
            assert!(serde_json::from_value::<LogicalPath>(serde_json::json!(path)).is_err());
        }
        assert!(LogicalPath::new("café/attachment.pdf").is_ok());
        assert!(LogicalPath::new("é".repeat(512)).is_ok());
        assert_eq!(LogicalPath::new("é".repeat(513)), Err(DocError::Invalid));
    }
}
