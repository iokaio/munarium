// SPDX-License-Identifier: Apache-2.0

use std::{collections::BTreeSet, sync::atomic::Ordering};

use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentRef, DocumentSyncPage, EnumerationPass, KnownDocumentLookup, LogicalPath, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::{
    api::{Route, VendorRecord},
    content::File,
    file_id,
    position::{Phase, Position, RequestPosition},
    DropboxSource,
};

#[derive(Deserialize)]
pub(crate) struct Listing {
    entries: Vec<VendorRecord<Entry>>,
    cursor: String,
    has_more: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = ".tag", rename_all = "snake_case")]
pub(crate) enum Entry {
    File(File),
    Folder { path_lower: Option<String> },
    Deleted { path_lower: Option<String> },
}

pub(crate) enum Observation {
    File(DocumentRef),
    Skip(DocSkip),
    Delete(String),
}

pub(crate) enum Scan {
    Page {
        observations: Vec<Observation>,
        next: Cursor,
        more: bool,
        idle: bool,
        enumeration: Option<EnumerationPass>,
    },
    Reset(Option<String>),
}

impl Scan {
    fn reset(position: &Position) -> Self {
        Self::Reset(position.enumeration().map(|(id, _, _)| id.to_owned()))
    }
}

enum Tombstone {
    Ignore,
    Delete(String),
    Rebaseline,
}

impl DropboxSource {
    pub(crate) async fn list_work(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<DocumentSyncPage> {
        let mut scan = self.scan(cursor, max_items, known, deadline).await?;
        let superseded = match &scan {
            Scan::Reset(pass_id) => pass_id.clone(),
            _ => None,
        };
        if superseded.is_some() && self.pass_opened.load(Ordering::Relaxed) {
            // Only a pass carried over from an earlier run can be superseded.
            // The next run opens a new source and resumes the saved cursor.
            return Err(DocError::Unavailable);
        }
        if matches!(scan, Scan::Reset(_))
            || matches!(
                &scan,
                Scan::Page {
                    enumeration: None,
                    more: false,
                    idle: true,
                    ..
                }
            )
        {
            // Reconcile unresolved tombstones and recheck sharing-only changes
            // via the worker's inventory.
            scan = self.scan(None, max_items, known, deadline).await?;
        }
        let Scan::Page {
            observations,
            next,
            more,
            mut enumeration,
            ..
        } = scan
        else {
            return Err(DocError::Unavailable);
        };
        let mut page = ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: Some(next),
            more,
        };
        let mut seen = BTreeSet::new();
        for observation in observations {
            match observation {
                Observation::Delete(id) => page.changes.push(DocChange::Delete {
                    id,
                    scope: self.scope.clone(),
                }),
                Observation::Skip(skip) => {
                    if enumeration.is_none() || skip.id.is_some() {
                        page.skipped.push(skip);
                    }
                }
                Observation::File(item) => {
                    let previous = known.lookup(&item.id).await?;
                    let digest = principal_digest(&item.read_principals);
                    match previous {
                        Some(old) if old.path != item.path => {
                            page.changes.push(DocChange::Moved {
                                item,
                                old_path: old.path,
                            });
                        }
                        Some(old)
                            if old
                                .principal_digest
                                .as_ref()
                                .is_some_and(|prior| prior != &digest) =>
                        {
                            page.changes.push(DocChange::AccessChanged { item });
                        }
                        Some(old)
                            if old.version == item.version
                                && old.principal_digest.as_ref() == Some(&digest) =>
                        {
                            if enumeration.is_some() {
                                seen.insert(item.id);
                            }
                        }
                        _ => page.changes.push(DocChange::Upsert { item }),
                    }
                }
            }
        }
        if let Some(pass) = &mut enumeration {
            // A repeated ID may be unchanged in one entry and changed or
            // skipped in another. The worker counts it through that event.
            for change in &page.changes {
                match change {
                    DocChange::Upsert { item }
                    | DocChange::Moved { item, .. }
                    | DocChange::AccessChanged { item } => {
                        seen.remove(&item.id);
                    }
                    DocChange::Delete { .. } => return Err(DocError::Invalid),
                }
            }
            for id in page.skipped.iter().filter_map(|skip| skip.id.as_ref()) {
                seen.remove(id);
            }
            pass.seen = seen.into_iter().collect();
        }
        let opens_pass = enumeration.as_ref().is_some_and(|pass| pass.first);
        let mut sync_page = DocumentSyncPage::from(DocumentListing { page, enumeration });
        if let Some(pass_id) = superseded {
            sync_page = sync_page.superseding(pass_id);
        }
        sync_page.validate(cursor, max_items)?;
        if !more {
            self.pass_opened.store(false, Ordering::Relaxed);
        } else if opens_pass {
            self.pass_opened.store(true, Ordering::Relaxed);
        }
        Ok(sync_page)
    }

    pub(crate) async fn scan(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<Scan> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let position = match cursor {
            Some(cursor) => Position::restore(cursor, &self.scope)?,
            None => Position::start(&self.scope, max_items),
        };
        let mut position = if matches!(position.phase, Phase::Refresh) {
            Position::start(&self.scope, max_items)
        } else {
            position
        };
        let listing: Listing = match &position.request {
            RequestPosition::Start { limit } => self
                .api
                .rpc(
                    Route::List,
                    json!({
                    "path": self.folder_path, "recursive": true, "include_deleted": false,
                            "include_non_downloadable_files": true, "include_mounted_folders": true,
                            "limit": limit,
                        }),
                    deadline,
                )
                .await
                .map_err(|error| {
                    if error.is_conflict("path", Some("not_found")) {
                        DocError::Unavailable
                    } else {
                        error.into()
                    }
                })?,
            RequestPosition::Continue { cursor } => {
                match self
                    .api
                    .rpc(Route::Continue, json!({"cursor": cursor}), deadline)
                    .await
                {
                    Ok(listing) => listing,
                    Err(error) if error.is_conflict("reset", None) => {
                        return Ok(Scan::reset(&position))
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let offset = match position.consumed(&listing.entries) {
            Ok(offset) => offset,
            Err(DocError::VersionChanged) => return Ok(Scan::reset(&position)),
            Err(error) => return Err(error),
        };
        let end = offset.saturating_add(max_items).min(listing.entries.len());
        let entries = &listing.entries[offset..end];
        let mut tombstones = BTreeSet::new();
        let mut deleted_ids = BTreeSet::new();
        for entry in entries {
            if let VendorRecord::Item(Entry::Deleted {
                path_lower: Some(path),
            }) = entry
            {
                if tombstones.contains(path.as_str()) {
                    continue;
                }
                let logical_path = if path == &self.folder_path {
                    None
                } else {
                    match self.logical_path(path) {
                        Ok(path) => Some(path),
                        Err(DocError::Invalid) => continue,
                        Err(error) => return Err(error),
                    }
                };
                let tombstone = match (&position.phase, logical_path) {
                    (Phase::Feed, Some(path)) => {
                        self.resolve_tombstone(&path, known, deadline).await?
                    }
                    (Phase::Feed, None) => Tombstone::Rebaseline,
                    _ => {
                        // The provider may delete an item already seen in this
                        // traversal. Publish the remaining observations and
                        // withhold the entire pass as deletion evidence.
                        position.mark_incomplete();
                        Tombstone::Ignore
                    }
                };
                match tombstone {
                    Tombstone::Ignore => {}
                    Tombstone::Delete(id) => {
                        deleted_ids.insert(id);
                    }
                    Tombstone::Rebaseline => return Ok(Scan::Reset(None)),
                }
                tombstones.insert(path.as_str());
            }
        }
        let mut observations: Vec<_> = deleted_ids
            .iter()
            .cloned()
            .map(Observation::Delete)
            .collect();
        for entry in entries {
            match entry {
                VendorRecord::Item(Entry::Deleted {
                    path_lower: Some(path),
                }) if tombstones.contains(path.as_str()) => continue,
                VendorRecord::Item(Entry::File(file)) if deleted_ids.contains(&file.id) => continue,
                _ => {}
            }
            if let Some(observation) = self.observe(entry, deadline).await? {
                if matches!(&observation, Observation::Skip(DocSkip { id: None, .. })) {
                    // An unidentified record may be a previously known file.
                    // Keep publishing the other observations, but withhold
                    // deletion evidence for this entire traversal.
                    position.mark_incomplete();
                }
                observations.push(observation);
            }
        }
        let pass = position
            .enumeration()
            .map(|(id, first, authoritative)| (id.to_owned(), first, authoritative));
        let (next, more) =
            position.advance(listing.cursor, listing.has_more, &listing.entries, end)?;
        let enumeration = pass.map(|(id, first, authoritative)| EnumerationPass {
            id,
            scope: self.scope.clone(),
            first,
            complete: authoritative && !more,
            seen: Vec::new(),
        });
        Ok(Scan::Page {
            idle: observations.is_empty() && tombstones.is_empty(),
            observations,
            next,
            more,
            enumeration,
        })
    }

    async fn resolve_tombstone(
        &self,
        path: &LogicalPath,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<Tombstone> {
        let exact = match known.lookup_path(path).await {
            Err(DocError::Invalid) => return Ok(Tombstone::Rebaseline),
            result => result?,
        };
        let Some((id, prior)) = exact else {
            return Ok(if known.has_present_descendants(path).await? {
                Tombstone::Rebaseline
            } else {
                Tombstone::Ignore
            });
        };
        if prior.path != *path || !file_id(&id) {
            return Err(DocError::Invalid);
        }
        // A rename's new metadata can arrive on another page. Confirm the
        // ID no longer resolves inside the scope before emitting a deletion.
        let Some(entry) = self.lookup_metadata(&id, deadline).await? else {
            return Ok(Tombstone::Delete(id));
        };
        let Entry::File(file) = entry else {
            return Err(DocError::Invalid);
        };
        if file.id != id {
            return Err(DocError::OutOfScope);
        }
        Ok(
            match file
                .path_lower
                .as_deref()
                .map(|path| self.logical_path(path))
            {
                Some(Ok(_)) => Tombstone::Ignore,
                Some(Err(DocError::OutOfScope)) => Tombstone::Delete(id),
                _ => Tombstone::Rebaseline,
            },
        )
    }

    async fn observe(
        &self,
        entry: &VendorRecord<Entry>,
        deadline: Instant,
    ) -> Result<Option<Observation>> {
        let entry = match entry {
            VendorRecord::Item(entry) => entry,
            VendorRecord::Unrecognized(value) => {
                if let Some(path) = value.get("path_lower").and_then(serde_json::Value::as_str) {
                    if self.logical_path(path) == Err(DocError::OutOfScope) {
                        return Err(DocError::OutOfScope);
                    }
                }
                let id = value
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| file_id(id))
                    .map(str::to_owned);
                return Ok(Some(Observation::Skip(DocSkip {
                    id,
                    reason: DocError::Invalid,
                })));
            }
        };
        let observation = match entry {
            Entry::File(file) => {
                let mut item = match self.describe(file, deadline).await {
                    Ok(item) => item,
                    Err(
                        reason @ (DocError::Invalid
                        | DocError::UnsupportedMedia
                        | DocError::VersionChanged),
                    ) => {
                        let id = file_id(&file.id).then(|| file.id.clone());
                        let reason = if reason == DocError::VersionChanged {
                            DocError::Invalid
                        } else {
                            reason
                        };
                        return Ok(Some(Observation::Skip(DocSkip { id, reason })));
                    }
                    Err(error) => return Err(error),
                };
                item.read_principals = self
                    .read_acl(
                        file.path()?,
                        file.sharing_info
                            .as_ref()
                            .map(|info| info.parent_shared_folder_id.as_str()),
                        deadline,
                    )
                    .await?;
                Observation::File(item)
            }
            Entry::Folder { path_lower } => {
                if let Some(path) = path_lower
                    .as_deref()
                    .filter(|path| *path != self.folder_path)
                {
                    match self.logical_path(path) {
                        Ok(_) => {}
                        Err(DocError::Invalid) => {
                            return Ok(Some(Observation::Skip(DocSkip {
                                id: None,
                                reason: DocError::Invalid,
                            })))
                        }
                        Err(error) => return Err(error),
                    }
                }
                return Ok(None);
            }
            Entry::Deleted { .. } => Observation::Skip(DocSkip {
                id: None,
                reason: DocError::Invalid,
            }),
        };
        Ok(Some(observation))
    }
}
