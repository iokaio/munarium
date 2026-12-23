// SPDX-License-Identifier: Apache-2.0
//! Version-pinned, resumable traversal of an operator-mounted directory.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    AclSupport, ChangeDetection, ChangePage, Cursor, DocCapabilities, DocChange, DocError,
    DocLimits, DocPosture, DocSkip, DocumentListing, DocumentListingWithProvenance,
    DocumentProvenance, DocumentRef, DocumentSource, DocumentSyncPage, EnumerationPass,
    FetchedDocument, KnownDocumentLookup, LogicalPath, Result,
};
use munarium_matrix_types::{document_sources::DocumentConnector, DocumentSourceDoc};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::{
    content_version, media_type, relative, scope_id, selected, skip_reason, snapshot_fingerprint,
    FolderEntry, FolderRoot,
};

/// Confines all reads to the operator's base and one asset-relative path.
pub struct FolderDocumentSource {
    base: PathBuf,
    path: String,
    scope: String,
    include: Vec<String>,
    exclude: Vec<String>,
    snapshot: Arc<Mutex<Option<CachedSnapshot>>>,
}

struct CachedSnapshot {
    pass: String,
    fingerprint: String,
    entries: Arc<Vec<FolderEntry>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    scope: String,
    fingerprint: String,
    pass: String,
    offset: usize,
    #[serde(default)]
    incomplete: bool,
}

struct PageData {
    listing: DocumentListingWithProvenance,
    supersede: Option<String>,
    retire: Vec<usize>,
}

// An unresponsive mounted filesystem must not occupy an unbounded number of
// blocking threads. A timed-out call holds this permit until its OS read ends.
fn filesystem_gate() -> Arc<Semaphore> {
    static GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(Semaphore::new(1))).clone()
}

async fn bounded<T: Send + 'static>(
    timeout: Duration,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::time::timeout(timeout, async move {
        let permit = filesystem_gate()
            .acquire_owned()
            .await
            .map_err(|_| DocError::Unavailable)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation()
        })
        .await
        .map_err(|_| DocError::Unavailable)?
    })
    .await
    .map_err(|_| DocError::Unavailable)?
}

// Cloud clients commonly append a suffix while downloading. Match the
// intended name as well, so an include such as **/*.md reports a partial
// report.md instead of silently hiding it. Both names must pass exclusions.
fn selected_for_scan(path: &str, include: &[String], exclude: &[String]) -> Result<bool> {
    if selected(path, include, exclude)? {
        return Ok(true);
    }
    if !selected(path, &[], exclude)? {
        return Ok(false);
    }
    let lower = path.to_ascii_lowercase();
    for suffix in [".partial", ".part", ".crdownload", ".tmp"] {
        if lower.ends_with(suffix) {
            let candidate = &path[..path.len() - suffix.len()];
            if candidate.is_empty() || candidate.ends_with('/') {
                return Ok(false);
            }
            return selected(candidate, include, exclude);
        }
    }
    Ok(false)
}

fn partial_download(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".partial", ".part", ".crdownload", ".tmp"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

impl FolderDocumentSource {
    pub fn from_asset(asset: &DocumentSourceDoc, base: PathBuf) -> Result<Self> {
        let spec = &asset.spec;
        if spec.connector != DocumentConnector::Folder
            || !base.is_absolute()
            || !spec.connection.credential_refs.is_empty()
            || !spec.egress.allow_hosts.is_empty()
            || !spec.acl_mapping.is_empty()
            || spec.connection.settings.len() != 1
        {
            return Err(DocError::Invalid);
        }
        let path = spec
            .connection
            .settings
            .get("path")
            .ok_or(DocError::Invalid)?
            .clone();
        relative(&path)?;
        let class = spec
            .source_class
            .as_deref()
            .filter(|class| spec.server_targets.contains_key(*class))
            .ok_or(DocError::Invalid)?;
        if scope_id(&asset.metadata.name, &path, class)? != spec.scope.id {
            return Err(DocError::OutOfScope);
        }
        Ok(Self {
            base,
            path,
            scope: spec.scope.id.clone(),
            include: spec.scope.include.clone(),
            exclude: spec.scope.exclude.clone(),
            snapshot: Arc::new(Mutex::new(None)),
        })
    }

    async fn scan(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<PageData> {
        self.scan_known(cursor, limits, None).await
    }

    async fn scan_known(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        mut known: Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<PageData> {
        let previous = cursor
            .map(|cursor| {
                serde_json::from_str::<Position>(cursor.as_str()).map_err(|_| DocError::Invalid)
            })
            .transpose()?;
        if previous.as_ref().is_some_and(|pos| pos.scope != self.scope) {
            return Err(DocError::OutOfScope);
        }
        let base = self.base.clone();
        let path = self.path.clone();
        let scope = self.scope.clone();
        let cache = self.snapshot.clone();
        let (entries, fingerprint, position, supersede) = bounded(limits.timeout, move || {
            let root = FolderRoot::open(&base, &path)?;
            let cached = {
                let cache = cache.lock().map_err(|_| DocError::Unavailable)?;
                previous.as_ref().and_then(|pos| {
                    cache
                        .as_ref()
                        .filter(|item| item.pass == pos.pass && item.fingerprint == pos.fingerprint)
                        .map(|item| (item.entries.clone(), item.fingerprint.clone()))
                })
            };
            let (entries, fingerprint) = match cached {
                Some(cached) => cached,
                None => {
                    let entries = Arc::new(root.snapshot()?);
                    let fingerprint = snapshot_fingerprint(&entries)?;
                    (entries, fingerprint)
                }
            };
            let (position, supersede) = match previous {
                Some(pos) if pos.fingerprint == fingerprint => (pos, None),
                Some(pos) => (
                    Position {
                        scope: scope.clone(),
                        fingerprint: fingerprint.clone(),
                        pass: uuid::Uuid::new_v4().to_string(),
                        offset: 0,
                        incomplete: false,
                    },
                    Some(pos.pass),
                ),
                None => (
                    Position {
                        scope: scope.clone(),
                        fingerprint: fingerprint.clone(),
                        pass: uuid::Uuid::new_v4().to_string(),
                        offset: 0,
                        incomplete: false,
                    },
                    None,
                ),
            };
            *cache.lock().map_err(|_| DocError::Unavailable)? = Some(CachedSnapshot {
                pass: position.pass.clone(),
                fingerprint: fingerprint.clone(),
                entries: entries.clone(),
            });
            if position.offset > entries.len() || limits.max_items == 0 {
                return Err(DocError::Invalid);
            }
            Ok((entries, fingerprint, position, supersede))
        })
        .await?;

        // Only consult stored metadata for items on this page. A missing or
        // incompatible record falls back to reading and hashing the file.
        let mut unchanged = BTreeMap::new();
        let mut count = 0;
        for entry in entries.iter().skip(position.offset) {
            if entry.failure.is_none()
                && !selected_for_scan(&entry.path, &self.include, &self.exclude)?
            {
                continue;
            }
            if count == limits.max_items {
                break;
            }
            count += 1;
            if entry.failure.is_some() || skip_reason(entry, limits.max_bytes).is_some() {
                continue;
            }
            if let Some(known) = known.as_deref_mut() {
                if let (Some(size), Some(modified), Some((known_size, known_modified))) = (
                    entry.size,
                    entry.modified,
                    known.folder_metadata(&entry.path).await?,
                ) {
                    let modified: DateTime<Utc> = modified.into();
                    if size == known_size && modified == known_modified {
                        unchanged.insert(entry.path.clone(), ());
                    }
                }
            }
        }

        let base = self.base.clone();
        let path = self.path.clone();
        let scope = self.scope.clone();
        let include = self.include.clone();
        let exclude = self.exclude.clone();
        let cache = self.snapshot.clone();
        bounded(limits.timeout, move || {
            let root = FolderRoot::open(&base, &path)?;
            let first = position.offset == 0;
            let mut changes = Vec::new();
            let mut skipped = Vec::new();
            let mut seen = Vec::new();
            let mut provenance = BTreeMap::new();
            let mut retire = Vec::new();
            let mut offset = position.offset;
            let mut incomplete = position.incomplete;
            while offset < entries.len()
                && changes.len() + skipped.len() + seen.len() < limits.max_items
            {
                let entry = &entries[offset];
                offset += 1;
                if let Some(reason) = entry.failure {
                    incomplete = true;
                    skipped.push(DocSkip {
                        id: Some(entry.path.clone()),
                        reason,
                    });
                    continue;
                }
                if !selected_for_scan(&entry.path, &include, &exclude)? {
                    continue;
                }
                let reason = skip_reason(entry, limits.max_bytes)
                    .or_else(|| (entry.path.len() > 256).then_some(DocError::Invalid));
                if let Some(reason) = reason {
                    if reason == DocError::OutOfScope
                        || (reason == DocError::Temporary && partial_download(&entry.path))
                    {
                        incomplete = true;
                    } else {
                        retire.push(skipped.len());
                    }
                    skipped.push(DocSkip {
                        id: Some(entry.path.clone()),
                        reason,
                    });
                    continue;
                }
                if unchanged.contains_key(&entry.path) {
                    seen.push(entry.path.clone());
                    continue;
                }
                let bytes = match root.read_bounded(&entry.path, limits.max_bytes) {
                    Ok(bytes) => bytes,
                    Err(reason) => {
                        // A single unstable or inaccessible file must not block
                        // the rest of the page or authorize a deletion sweep.
                        incomplete = true;
                        skipped.push(DocSkip {
                            id: Some(entry.path.clone()),
                            reason,
                        });
                        continue;
                    }
                };
                let version = content_version(&bytes);
                let media = media_type(&entry.path)
                    .ok_or(DocError::UnsupportedMedia)?
                    .to_owned();
                let modified: DateTime<Utc> = entry.modified.ok_or(DocError::Unavailable)?.into();
                let item = DocumentRef {
                    id: entry.path.clone(),
                    scope: scope.clone(),
                    path: LogicalPath::new(&entry.path)?,
                    version: version.clone(),
                    size: entry.size,
                    media_type: media.clone(),
                    modified_at: modified,
                    read_principals: vec![],
                    export_media_type: None,
                };
                let mut attributes = BTreeMap::new();
                attributes.insert("source_kind".into(), "folder".into());
                attributes.insert("relative_path".into(), entry.path.clone());
                attributes.insert("size".into(), bytes.len().to_string());
                attributes.insert("mtime".into(), modified.to_rfc3339());
                attributes.insert("content_sha256".into(), version.clone());
                provenance.insert(
                    changes.len(),
                    DocumentProvenance {
                        source_item_id: entry.path.clone(),
                        source_version: version,
                        source_media_type: media.clone(),
                        export_media_type: media,
                        exporter_version: "folder@1".into(),
                        attributes,
                    },
                );
                changes.push(DocChange::Upsert { item });
            }
            let more = offset < entries.len();
            if !more {
                *cache.lock().map_err(|_| DocError::Unavailable)? = None;
                if !incomplete && snapshot_fingerprint(&root.snapshot()?)? != fingerprint {
                    return Err(DocError::VersionChanged);
                }
            }
            let next = if more {
                Some(Cursor::try_new(
                    serde_json::to_string(&Position {
                        offset,
                        incomplete,
                        ..position.clone()
                    })
                    .map_err(|_| DocError::Invalid)?,
                )?)
            } else {
                None
            };
            Ok(PageData {
                listing: DocumentListingWithProvenance {
                    listing: DocumentListing {
                        page: ChangePage {
                            changes,
                            skipped,
                            next_cursor: next,
                            more,
                        },
                        enumeration: Some(EnumerationPass {
                            id: position.pass,
                            scope,
                            first,
                            complete: !more && !incomplete,
                            seen,
                        }),
                    },
                    provenance,
                },
                supersede,
                retire,
            })
        })
        .await
    }
}

#[async_trait]
impl DocumentSource for FolderDocumentSource {
    fn kind(&self) -> &'static str {
        "folder"
    }
    fn connector_version(&self) -> &'static str {
        "folder@1"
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
    fn incomplete_cursor(&self, cursor: &Cursor) -> Result<Cursor> {
        let mut position: Position =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if position.scope != self.scope {
            return Err(DocError::OutOfScope);
        }
        position.incomplete = true;
        Cursor::try_new(serde_json::to_string(&position).map_err(|_| DocError::Invalid)?)
    }
    async fn probe(&self) -> Result<DocPosture> {
        let base = self.base.clone();
        let path = self.path.clone();
        bounded(Duration::from_secs(10), move || {
            FolderRoot::open(&base, &path)?.snapshot()?;
            Ok(())
        })
        .await?;
        Ok(DocPosture { identity: self.scope.clone(), granted_scopes: vec![], read_only_proven: false, warning: Some("The filesystem has no portable ACL; mount it read-only and enforce access through the Server class.".into()) })
    }
    async fn list_changes(&self, cursor: Option<&Cursor>, limits: DocLimits) -> Result<ChangePage> {
        Ok(self.scan(cursor, limits).await?.listing.listing.page)
    }
    async fn list_sync_page(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
    ) -> Result<DocumentSyncPage> {
        let data = self.scan_known(cursor, limits, Some(known)).await?;
        let mut page = DocumentSyncPage::from(data.listing);
        if let Some(pass) = data.supersede {
            page = page.superseding(pass);
        }
        for index in data.retire {
            page = page.retiring_skip(index, self.scope.clone());
        }
        Ok(page)
    }
    async fn fetch(&self, item: &DocumentRef, limits: DocLimits) -> Result<FetchedDocument> {
        if item.scope != self.scope
            || item.id != item.path.as_str()
            || !selected(&item.id, &self.include, &self.exclude)?
        {
            return Err(DocError::OutOfScope);
        }
        let base = self.base.clone();
        let path = self.path.clone();
        let id = item.id.clone();
        let expected = item.version.clone();
        let media = item.media_type.clone();
        bounded(limits.timeout, move || {
            if media_type(&id) != Some(media.as_str()) {
                return Err(DocError::UnsupportedMedia);
            }
            let bytes = FolderRoot::open(&base, &path)?.read_bounded(&id, limits.max_bytes)?;
            let version = content_version(&bytes);
            if version != expected {
                return Err(DocError::VersionChanged);
            }
            Ok(FetchedDocument {
                bytes,
                media_type: media,
                version,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_types::{parse_asset, Asset};

    fn asset() -> DocumentSourceDoc {
        let scope = scope_id("docs", "files", "readers").unwrap();
        let yaml = format!(
            r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {{name: docs, version: 1}}
spec:
  connector: folder
  connection: {{settings: {{path: files}}}}
  egress: {{allowHosts: []}}
  scope: {{id: "{scope}", mediaTypes: [text/plain]}}
  maxBytes: 1024
  serverTargets:
    readers: {{label: docs, pathPrefix: uploads/readers, principal: loader, credentialRef: env:INGEST}}
  sourceClass: readers
  unmapped: skip
"#
        );
        let asset = parse_asset(&yaml).unwrap();
        assert!(asset.validate().is_empty(), "{:?}", asset.validate());
        let Asset::DocumentSource(doc) = asset else {
            panic!("document source expected")
        };
        *doc
    }

    #[test]
    fn json_asset_from_sdk_uses_the_same_service_grammar() {
        let scope = scope_id("docs", "files", "readers").unwrap();
        let json = serde_json::json!({
            "apiVersion": "munarium.ioka.io/v1", "kind": "DocumentSource",
            "metadata": {"name": "docs", "version": 2},
            "spec": {
                "connector": "folder", "connection": {"settings": {"path": "files"}},
                "egress": {"allowHosts": []},
                "scope": {"id": scope, "include": ["**/*.txt"], "exclude": ["private/**"], "mediaTypes": ["text/plain"]},
                "maxBytes": 4096,
                "serverTargets": {"readers": {"label": "fictional", "pathPrefix": "uploads/readers", "principal": "loader", "credentialRef": "env:INGEST"}},
                "sourceClass": "readers", "unmapped": "skip"
            }
        });
        let parsed = parse_asset(&json.to_string()).unwrap();
        assert!(parsed.validate().is_empty(), "{:?}", parsed.validate());
    }

    #[test]
    fn partial_downloads_follow_selection_and_exclusions() {
        let include = vec!["**/*.txt".into()];
        let exclude = vec!["private/**".into(), "*.tmp".into()];
        assert!(selected_for_scan("reports/report.txt.part", &include, &exclude).unwrap());
        assert!(selected_for_scan("reports/report.txt.CRDOWNLOAD", &include, &exclude).unwrap());
        assert!(!selected_for_scan("private/report.txt.part", &include, &exclude).unwrap());
        assert!(!selected_for_scan("reports/image.pdf.part", &include, &exclude).unwrap());
        assert!(!selected_for_scan(".tmp", &include, &exclude).unwrap());
    }

    #[tokio::test]
    async fn timed_out_operation_releases_its_gate_after_the_os_call_returns() {
        let (sender, receiver) = std::sync::mpsc::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(bounded(Duration::from_secs(1), move || {
            let _ = started.send(());
            let _ = receiver.recv();
            Ok(())
        }));
        tokio::time::timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let result = task.await.unwrap();
        assert_eq!(result, Err(DocError::Unavailable));
        sender.send(()).unwrap();
        assert_eq!(bounded(Duration::from_secs(5), || Ok(())).await, Ok(()));
    }

    #[tokio::test]
    async fn pages_bind_to_snapshot_and_fetch_checks_content_version() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"alpha").unwrap();
        std::fs::write(folder.join("b.txt"), b"beta").unwrap();
        std::fs::write(folder.join("empty.txt"), []).unwrap();
        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 1,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let first = source.scan(None, limits).await.unwrap();
        first.listing.validate(None, 1).unwrap();
        let page = first.listing.listing.page;
        assert!(page.more);
        let DocChange::Upsert { item } = &page.changes[0] else {
            panic!("upsert expected")
        };
        let item = item.clone();
        assert_eq!(source.fetch(&item, limits).await.unwrap().bytes, b"alpha");
        let cursor = page.next_cursor.unwrap();
        let second = source.scan(Some(&cursor), limits).await.unwrap();
        second.listing.validate(Some(&cursor), 1).unwrap();
        assert!(!second.listing.listing.enumeration.as_ref().unwrap().first);
        std::fs::write(folder.join("a.txt"), b"changed").unwrap();
        assert_eq!(
            source.fetch(&item, limits).await.unwrap_err(),
            DocError::VersionChanged
        );
        let cached = source.scan(Some(&cursor), limits).await.unwrap();
        let last_cursor = cached.listing.listing.page.next_cursor.unwrap();
        assert_eq!(
            source.scan(Some(&last_cursor), limits).await.err(),
            Some(DocError::VersionChanged)
        );
        let reopened = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let replacement = reopened.scan(Some(&cursor), limits).await.unwrap();
        assert!(replacement.supersede.is_some());
        assert!(replacement.listing.listing.enumeration.unwrap().first);
    }

    #[tokio::test]
    async fn empty_entries_are_reported_without_an_upload() {
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("files")).unwrap();
        std::fs::write(base.path().join("files/empty.txt"), []).unwrap();
        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 4,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let data = source.scan(None, limits).await.unwrap();
        data.listing.validate(None, 4).unwrap();
        assert!(data.listing.listing.page.changes.is_empty());
        assert_eq!(data.listing.listing.page.skipped[0].reason, DocError::Empty);
        assert!(data.listing.listing.enumeration.unwrap().complete);
    }

    #[tokio::test]
    async fn matching_known_metadata_is_seen_without_an_upsert() {
        struct Known(u64, DateTime<Utc>);
        #[async_trait]
        impl KnownDocumentLookup for Known {
            async fn lookup(
                &mut self,
                _: &str,
            ) -> Result<Option<munarium_matrix_docsource::KnownDocument>> {
                Ok(None)
            }
            async fn folder_metadata(&mut self, _: &str) -> Result<Option<(u64, DateTime<Utc>)>> {
                Ok(Some((self.0, self.1)))
            }
        }
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        let metadata = std::fs::metadata(&file).unwrap();
        let mut known = Known(metadata.len(), metadata.modified().unwrap().into());
        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 4,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let page = source
            .list_sync_page(None, limits, &mut known)
            .await
            .unwrap()
            .listing
            .listing;
        assert!(page.page.changes.is_empty());
        assert_eq!(page.enumeration.unwrap().seen, vec!["a.txt"]);
        std::fs::write(&file, b"changed length").unwrap();
        let page = source
            .list_sync_page(None, limits, &mut known)
            .await
            .unwrap()
            .listing
            .listing;
        assert_eq!(page.page.changes.len(), 1);
        assert!(page.enumeration.unwrap().seen.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn invalid_entry_is_skipped_without_blocking_valid_documents() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("bad:name.txt"), b"invalid name").unwrap();
        std::fs::write(folder.join("good.txt"), b"valid").unwrap();
        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 8,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let result = source.scan(None, limits).await.unwrap().listing.listing;
        assert_eq!(result.page.changes.len(), 1);
        assert_eq!(result.page.skipped.len(), 1);
        assert_eq!(result.page.skipped[0].reason, DocError::Invalid);
        assert!(!result.enumeration.unwrap().complete);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_utf8_name_and_symlink_are_skipped_without_a_deletion_sweep() {
        use std::os::unix::{ffi::OsStringExt, fs::symlink};

        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("good.txt"), b"valid").unwrap();
        let invalid_name = std::ffi::OsString::from_vec(b"invalid-\xff.txt".to_vec());
        std::fs::write(folder.join(invalid_name), b"invalid name").unwrap();
        symlink("good.txt", folder.join("link.txt")).unwrap();

        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 8,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let data = source.scan(None, limits).await.unwrap();
        let listing = data.listing.listing;
        assert_eq!(listing.page.changes.len(), 1);
        assert_eq!(listing.page.skipped.len(), 2);
        assert!(listing
            .page
            .skipped
            .iter()
            .any(|skip| skip.reason == DocError::Invalid));
        assert!(listing.page.skipped.iter().any(|skip| {
            skip.id.as_deref() == Some("link.txt") && skip.reason == DocError::OutOfScope
        }));
        assert!(data.retire.is_empty());
        assert!(!listing.enumeration.unwrap().complete);
    }

    #[tokio::test]
    async fn a_selected_partial_download_prevents_a_deletion_sweep() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("report.txt.part"), b"downloading").unwrap();
        let mut doc = asset();
        doc.spec.scope.include = vec!["**/*.txt".into()];
        let source = FolderDocumentSource::from_asset(&doc, base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 4,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let page = source.scan(None, limits).await.unwrap().listing.listing;
        assert_eq!(page.page.skipped[0].reason, DocError::Temporary);
        assert!(!page.page.more);
        assert!(!page.enumeration.unwrap().complete);
    }

    #[tokio::test]
    async fn partial_status_survives_a_paged_scan_and_connector_restart() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt.part"), b"downloading").unwrap();
        std::fs::write(folder.join("z.txt"), b"complete").unwrap();
        let doc = asset();
        let limits = DocLimits {
            max_items: 1,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let source = FolderDocumentSource::from_asset(&doc, base.path().to_owned()).unwrap();
        let first = source.scan(None, limits).await.unwrap().listing.listing;
        assert_eq!(first.page.skipped[0].reason, DocError::Temporary);
        assert!(first.page.more);
        let cursor = first.page.next_cursor.unwrap();
        let reopened = FolderDocumentSource::from_asset(&doc, base.path().to_owned()).unwrap();
        let last = reopened
            .scan(Some(&cursor), limits)
            .await
            .unwrap()
            .listing
            .listing;
        assert!(!last.page.more);
        assert!(!last.enumeration.unwrap().complete);
    }

    #[tokio::test]
    async fn a_fetch_failure_marks_the_resume_cursor_incomplete() {
        let base = tempfile::tempdir().unwrap();
        let folder = base.path().join("files");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"first").unwrap();
        std::fs::write(folder.join("b.txt"), b"second").unwrap();
        let source = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let limits = DocLimits {
            max_items: 1,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
        };
        let first = source.scan(None, limits).await.unwrap().listing.listing;
        let cursor = source
            .incomplete_cursor(&first.page.next_cursor.unwrap())
            .unwrap();
        let reopened = FolderDocumentSource::from_asset(&asset(), base.path().to_owned()).unwrap();
        let last = reopened
            .scan(Some(&cursor), limits)
            .await
            .unwrap()
            .listing
            .listing;
        assert!(!last.page.more);
        assert!(!last.enumeration.unwrap().complete);
        assert_eq!(last.page.changes.len(), 1);
    }
}
