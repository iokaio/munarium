// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentRef, EnumerationPass, KnownDocument, KnownDocumentLookup, Result,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::{
    http::{json, Failure, META_LIMIT},
    model::{
        check_id, decode_row, Change, FeedPage, File, FilePage, StartPage, FILE_FIELDS, FOLDER,
    },
    segment, GoogleDrive, ScopePath,
};

const CURSOR_FORMAT: u8 = 5;
const MAX_SCAN_DEPTH: u8 = 32;
const MAX_SCAN_RESTARTS: usize = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    format: u8,
    scope: String,
    feed: String,
    phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_scan_started_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum Phase {
    Scan {
        pass_id: String,
        stack: Vec<Folder>,
        page_size: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        restarted_pages: Vec<String>,
    },
    Feed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    id: String,
    page: Option<String>,
    depth: u8,
    offset: usize,
    page_digest: Option<String>,
}

type FolderPages = HashMap<(String, Option<String>), FilePage>;

struct ScanLimits {
    page_size: usize,
    count: usize,
    deadline: Instant,
}

impl Position {
    fn resume(
        cursor: &Cursor,
        scope: &str,
        root: &str,
        count: usize,
    ) -> Result<(Self, Option<String>)> {
        cursor.validate()?;
        let mut wire: Value =
            serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        // Format 4 used an unchecked row anchor. Keep its feed checkpoint,
        // but replace any unfinished pass before accepting more visits.
        let restart = wire["format"] == 4 && wire["phase"].get("Scan").is_some();
        let mut superseded = None;
        if restart {
            let phase = wire["phase"].as_object().ok_or(DocError::Invalid)?;
            let scan = phase["Scan"].as_object().ok_or(DocError::Invalid)?;
            if phase.len() != 1
                || scan.len() != 3
                || !scan.get("page_size").is_some_and(Value::is_u64)
            {
                return Err(DocError::Invalid);
            }
            let id = scan
                .get("pass_id")
                .and_then(Value::as_str)
                .filter(|id| (1..=256).contains(&id.len()))
                .ok_or(DocError::Invalid)?;
            let stack = scan
                .get("stack")
                .and_then(Value::as_array)
                .ok_or(DocError::Invalid)?;
            // A feed page can checkpoint a scan before its first page opens.
            // Only a scan that already returned a page has an active visit epoch.
            let queued = matches!(stack.as_slice(), [frame] if frame["id"] == root
                && frame["depth"] == 1 && frame["page"].is_null() && frame["offset"] == 0);
            if !queued {
                superseded = Some(id.to_owned());
            }
            wire["phase"] = Value::String("Feed".into());
        }
        let mut position: Self = serde_json::from_value(wire).map_err(|_| DocError::Invalid)?;
        if !matches!(position.format, 4 | CURSOR_FORMAT) || position.feed.is_empty() {
            return Err(DocError::Invalid);
        }
        if position.scope != scope {
            return Err(DocError::OutOfScope);
        }
        position.format = CURSOR_FORMAT;
        if restart {
            position.begin_scan(root, count, Vec::new())?;
        }
        Ok((position, superseded))
    }

    fn begin_scan(
        &mut self,
        root: &str,
        page_size: usize,
        restarted_pages: Vec<String>,
    ) -> Result<()> {
        let mut pass_id = [0u8; 16];
        SystemRandom::new()
            .fill(&mut pass_id)
            .map_err(|_| DocError::Unavailable)?;
        self.phase = Phase::Scan {
            pass_id: hex::encode(pass_id),
            stack: vec![Folder::new(root.to_owned(), 1)],
            page_size,
            restarted_pages,
        };
        Ok(())
    }
}

impl Folder {
    fn new(id: String, depth: u8) -> Self {
        Self {
            id,
            page: None,
            depth,
            offset: 0,
            page_digest: None,
        }
    }

    fn restart_key(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.id.as_bytes());
        if let Some(page) = &self.page {
            // Drive IDs are ASCII graphic, while vendor page tokens are opaque.
            hash.update([0]);
            hash.update(page.as_bytes());
        }
        hex::encode(hash.finalize())
    }
}

fn validate_scan(
    root: &str,
    pass_id: &str,
    stack: &[Folder],
    page_size: usize,
    restarted_pages: &[String],
) -> Result<()> {
    let mut folders = HashSet::new();
    let mut restarts = HashSet::new();
    if stack.is_empty()
        || stack.len() > usize::from(MAX_SCAN_DEPTH)
        || !(1..=256).contains(&pass_id.len())
        || !(1..=100).contains(&page_size)
        || restarted_pages.len() > MAX_SCAN_RESTARTS
        || restarted_pages
            .iter()
            .any(|page| !valid_digest(page) || !restarts.insert(page))
        || stack.windows(2).any(|pair| pair[0].depth >= pair[1].depth)
        || stack.iter().any(|frame| {
            !(1..=MAX_SCAN_DEPTH).contains(&frame.depth)
                || (frame.depth == 1) != (frame.id == root)
                || check_id(&frame.id).is_err()
                || !folders.insert(&frame.id)
                || frame.page.as_deref() == Some("")
                || frame.offset >= page_size
                || (frame.offset == 0) != frame.page_digest.is_none()
                || frame
                    .page_digest
                    .as_deref()
                    .is_some_and(|digest| !valid_digest(digest))
        })
    {
        return Err(DocError::Invalid);
    }
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl GoogleDrive {
    fn delete(&self, id: &str) -> DocChange {
        DocChange::Delete {
            id: id.to_owned(),
            scope: self.scope.clone(),
        }
    }

    async fn start_token(&self, deadline: Instant) -> Result<String> {
        let mut query = vec![("supportsAllDrives", "true")];
        self.add_drive(&mut query);
        let response = self
            .get(&["changes", "startPageToken"], &query, deadline)
            .await?;
        json::<StartPage>(response, META_LIMIT)
            .await?
            .start_page_token
            .filter(|token| !token.is_empty())
            .ok_or(DocError::Invalid)
    }

    pub(crate) async fn advance_with_pass(
        &self,
        previous: Option<&Cursor>,
        max_items: usize,
        deadline: Instant,
        now: DateTime<Utc>,
        mut known: Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<(DocumentListing, Option<String>)> {
        if max_items == 0 {
            return Err(DocError::Invalid);
        }
        let count = max_items.min(100);
        let root = self.config.root.id();
        let (mut position, mut superseded) = match previous {
            Some(cursor) => Position::resume(cursor, &self.scope, root, count)?,
            None => {
                let mut position = Position {
                    format: CURSOR_FORMAT,
                    scope: self.scope.clone(),
                    feed: self.start_token(deadline).await?,
                    phase: Phase::Feed,
                    last_scan_started_at: None,
                };
                position.begin_scan(root, count, Vec::new())?;
                (position, None)
            }
        };
        // Neither the old pass's visits nor observations from its replay can
        // complete a replacement pass. Its bounded restart history carries on.
        for _ in 0..=MAX_SCAN_RESTARTS {
            let mut result = DocumentListing::from(ChangePage {
                changes: Vec::new(),
                skipped: Vec::new(),
                next_cursor: None,
                more: false,
            });
            let phase = std::mem::replace(&mut position.phase, Phase::Feed);
            match phase {
                Phase::Scan {
                    pass_id,
                    mut stack,
                    page_size,
                    mut restarted_pages,
                } => {
                    validate_scan(root, &pass_id, &stack, page_size, &restarted_pages)?;
                    let first = matches!(stack.as_slice(), [frame]
                        if frame.id == root && frame.page.is_none() && frame.offset == 0);
                    if first || position.last_scan_started_at.is_none() {
                        position.last_scan_started_at = Some(now);
                    }
                    if known.is_some() {
                        result.enumeration = Some(EnumerationPass {
                            id: pass_id.clone(),
                            scope: self.scope.clone(),
                            first,
                            complete: false,
                            seen: Vec::new(),
                        });
                    }
                    // A folder-only page can lead straight to a document page.
                    // Bound the work even when the tree contains no documents.
                    let scan_limits = ScanLimits {
                        page_size,
                        count,
                        deadline,
                    };
                    let mut pages = FolderPages::new();
                    let mut restart = None;
                    for _ in 0..16 {
                        restart = self
                            .scan(
                                &mut stack,
                                &mut result,
                                &scan_limits,
                                &mut pages,
                                &mut known,
                            )
                            .await?;
                        if restart.is_some() || observations(&result) > 0 || stack.is_empty() {
                            break;
                        }
                    }
                    if let Some(page) = restart {
                        if restarted_pages.len() >= MAX_SCAN_RESTARTS
                            || restarted_pages.contains(&page)
                        {
                            return Err(DocError::Unavailable);
                        }
                        if !first {
                            superseded = Some(pass_id);
                        }
                        restarted_pages.push(page);
                        position.begin_scan(root, count, restarted_pages)?;
                        continue;
                    }
                    result.page.more = !stack.is_empty();
                    if result.page.more {
                        position.phase = Phase::Scan {
                            pass_id,
                            stack,
                            page_size,
                            restarted_pages,
                        };
                    }
                }
                Phase::Feed => {
                    self.feed(&mut position, &mut result, count, deadline, &mut known)
                        .await?;
                    if matches!(position.phase, Phase::Feed) {
                        // Give the feed a turn before starting a pass, even
                        // if the preceding pass took longer than the interval.
                        let last_scan = *position.last_scan_started_at.get_or_insert(now);
                        if now < last_scan || now - last_scan >= self.reconciliation_interval {
                            position.begin_scan(root, count, Vec::new())?;
                            result.page.more = true;
                        }
                    }
                }
            }
            if result
                .page
                .skipped
                .iter()
                .any(|skip| skip.reason == DocError::Denied)
            {
                // Keep the prior checkpoint on both entry points. This page
                // cannot complete an enumeration or advance the change feed.
                result.page.more = false;
                result.page.next_cursor = previous.cloned();
                result.validate(previous, max_items)?;
                return Ok((result, superseded));
            }
            if let Some(pass) = &mut result.enumeration {
                pass.complete = !result.page.more;
            }
            return Ok((finish(position, result, previous, max_items)?, superseded));
        }
        Err(DocError::Unavailable)
    }

    fn add_drive<'a>(&'a self, query: &mut Vec<(&'a str, &'a str)>) {
        if let Some(drive) = self.config.root.drive_id() {
            query.push(("driveId", drive));
        }
    }

    async fn scan(
        &self,
        stack: &mut Vec<Folder>,
        result: &mut DocumentListing,
        limits: &ScanLimits,
        pages: &mut FolderPages,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<Option<String>> {
        let ScanLimits {
            page_size,
            count,
            deadline,
        } = *limits;
        let mut folder = stack.pop().ok_or(DocError::Invalid)?;
        let root = folder.id == self.config.root.id();
        let verified = if root {
            let file = self
                .root_file(deadline)
                .await?
                .ok_or(DocError::OutOfScope)?;
            if file.listing_denied() {
                result.page.skipped.push(DocSkip {
                    id: Some(folder.id),
                    reason: DocError::Denied,
                });
                return Ok(None);
            }
            Ok(true)
        } else {
            match self.file(&folder.id, deadline).await {
                Ok(file) if file.mime_type == FOLDER => match self.path(&file, deadline).await? {
                    ScopePath::Present(_) if !file.listing_denied() => Ok(true),
                    ScopePath::Present(_) => {
                        result.page.skipped.push(DocSkip {
                            id: Some(folder.id.clone()),
                            reason: DocError::Denied,
                        });
                        Ok(false)
                    }
                    ScopePath::Absent => Ok(false),
                    ScopePath::Unrepresentable if result.enumeration.is_some() => {
                        Err(DocError::Invalid)
                    }
                    ScopePath::Unrepresentable => {
                        result.page.skipped.push(DocSkip {
                            id: Some(folder.id.clone()),
                            reason: DocError::Invalid,
                        });
                        Ok(false)
                    }
                },
                Ok(_) => Err(DocError::Invalid),
                Err(Failure::Missing) => Ok(false),
                Err(error) => Err(error.into()),
            }
        }?;
        if verified {
            let size = page_size.to_string();
            let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
            let parent = folder.id.replace('\\', "\\\\").replace('\'', "\\'");
            let filter = format!("'{parent}' in parents and trashed = false");
            let shared = self.config.root.drive_id().is_some();
            let mut query = vec![
                ("q", filter.as_str()),
                ("fields", fields.as_str()),
                ("pageSize", size.as_str()),
                ("spaces", "drive"),
                ("orderBy", "name"),
                ("supportsAllDrives", "true"),
                (
                    "includeItemsFromAllDrives",
                    if shared { "true" } else { "false" },
                ),
                ("corpora", if shared { "drive" } else { "user" }),
            ];
            self.add_drive(&mut query);
            if let Some(cursor) = folder.page.as_deref() {
                query.push(("pageToken", cursor));
            }
            let key = (folder.id.clone(), folder.page.clone());
            let page = match pages.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let response = match self.get(&["files"], &query, deadline).await {
                        Ok(response) => response,
                        Err(
                            Failure::Missing | Failure::Gone | Failure::Source(DocError::Invalid),
                        ) if folder.page.is_some() => return Ok(Some(folder.restart_key())),
                        Err(error) => return Err(error.into()),
                    };
                    entry.insert(json(response, META_LIMIT).await?)
                }
            };
            if page.incomplete_search {
                return Err(DocError::Unavailable);
            }
            if page.files.len() > page_size {
                return Err(DocError::Invalid);
            }
            let length = page.files.len();
            let digest = page_digest(page)?;
            if folder
                .page_digest
                .as_ref()
                .is_some_and(|prior| prior != &digest)
                || folder.offset > length
            {
                return Ok(Some(folder.restart_key()));
            }
            let mut child = None;
            for (index, row) in page.files.iter().enumerate().skip(folder.offset) {
                if observations(result) >= count {
                    break;
                }
                folder.offset = index + 1;
                let mime = row.get("mimeType").and_then(serde_json::Value::as_str);
                let could_be_folder = mime.is_none_or(|mime| mime == FOLDER);
                let file = match decode_row::<File>(row.clone(), "id") {
                    Ok(file) => file,
                    Err(skip) => {
                        if result.enumeration.is_some() && (skip.id.is_none() || could_be_folder) {
                            return Err(DocError::Invalid);
                        }
                        result.page.skipped.push(skip);
                        continue;
                    }
                };
                if check_id(&file.id).is_err() {
                    if result.enumeration.is_some() {
                        return Err(DocError::Invalid);
                    }
                    result.page.skipped.push(DocSkip {
                        id: None,
                        reason: DocError::Invalid,
                    });
                    continue;
                }
                let parents = file.parents.as_deref().unwrap_or_default();
                if parents.len() > 1
                    && parents.contains(&folder.id)
                    && !file.mime_type.is_empty()
                    && file.mime_type != FOLDER
                    && self.config.root.contains(&file)
                    && !file.trashed
                {
                    result.page.skipped.push(DocSkip {
                        id: Some(file.id),
                        reason: DocError::Invalid,
                    });
                    continue;
                }
                if parents != std::slice::from_ref(&folder.id)
                    || !self.config.root.contains(&file)
                    || file.trashed
                {
                    if result.enumeration.is_some() {
                        return Err(DocError::OutOfScope);
                    }
                    result.page.skipped.push(DocSkip {
                        id: None,
                        reason: DocError::OutOfScope,
                    });
                    continue;
                }
                if file.mime_type == FOLDER {
                    if file.id == folder.id
                        || stack.iter().any(|frame| frame.id == file.id)
                        || file.id == self.config.root.id()
                        || segment(&file.name).is_err()
                    {
                        if result.enumeration.is_some() {
                            return Err(DocError::Invalid);
                        }
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Invalid,
                        });
                    } else if file.listing_denied() {
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::Denied,
                        });
                    } else if folder.depth == MAX_SCAN_DEPTH {
                        if result.enumeration.is_some() {
                            return Err(DocError::TooLarge);
                        }
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id),
                            reason: DocError::TooLarge,
                        });
                    } else {
                        child = Some(Folder::new(file.id, folder.depth + 1));
                        break;
                    }
                } else {
                    if file.mime_type.is_empty() && result.enumeration.is_some() {
                        return Err(DocError::Invalid);
                    }
                    self.observe(&file, result, deadline, known).await?;
                }
            }
            if folder.offset < length {
                folder.page_digest = Some(digest);
                stack.push(folder);
            } else {
                if let Some(next) = page
                    .next_page_token
                    .as_ref()
                    .filter(|token| !token.is_empty())
                {
                    if Some(next) == folder.page.as_ref() {
                        return Err(DocError::Invalid);
                    }
                    folder.page = Some(next.clone());
                    folder.offset = 0;
                    folder.page_digest = None;
                    stack.push(folder);
                }
                pages.remove(&key);
            }
            if let Some(child) = child {
                stack.push(child);
            }
        }
        Ok(None)
    }

    async fn feed(
        &self,
        position: &mut Position,
        result: &mut DocumentListing,
        count: usize,
        deadline: Instant,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<()> {
        let size = count.to_string();
        let fields = format!("nextPageToken,newStartPageToken,changes(changeType,fileId,driveId,removed,file({FILE_FIELDS}))");
        let mut query = vec![
            ("pageToken", position.feed.as_str()),
            ("pageSize", size.as_str()),
            ("fields", fields.as_str()),
            ("includeRemoved", "true"),
            ("includeCorpusRemovals", "true"),
            ("spaces", "drive"),
            ("supportsAllDrives", "true"),
            (
                "includeItemsFromAllDrives",
                if self.config.root.drive_id().is_some() {
                    "true"
                } else {
                    "false"
                },
            ),
        ];
        self.add_drive(&mut query);
        let response = match self.get(&["changes"], &query, deadline).await {
            Ok(response) => response,
            Err(Failure::Missing | Failure::Gone) => {
                position.feed = self.start_token(deadline).await?;
                position.begin_scan(self.config.root.id(), count, Vec::new())?;
                result.page.more = true;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let page: FeedPage = json(response, META_LIMIT).await?;
        if page.changes.len() > count {
            return Err(DocError::Invalid);
        }
        let (next, more) = match (
            page.next_page_token.filter(|token| !token.is_empty()),
            page.new_start_page_token.filter(|token| !token.is_empty()),
        ) {
            (Some(next), None) if next != position.feed => (next, true),
            (None, Some(next)) => (next, false),
            _ => return Err(DocError::Invalid),
        };
        let mut rescan = false;
        for row in page.changes {
            let change = match decode_row::<Change>(row, "fileId") {
                Ok(change) => change,
                Err(skip) => {
                    result.page.skipped.push(skip);
                    continue;
                }
            };
            match change.change_type.as_str() {
                "drive"
                    if change.drive_id.as_deref() == self.config.root.drive_id()
                        && change.drive_id.is_some() =>
                {
                    if change.removed {
                        result.page.skipped.push(DocSkip {
                            id: change.drive_id,
                            reason: DocError::Denied,
                        });
                    } else {
                        rescan = true;
                    }
                }
                "drive" => {}
                "file" => {
                    let Some(id) = change.file_id.filter(|id| check_id(id).is_ok()) else {
                        result.page.skipped.push(DocSkip {
                            id: None,
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    let file = change.file.filter(|file| file.id == id);
                    if change.removed {
                        if lookup(known, &id).await?.is_some() {
                            result.page.changes.push(self.delete(&id));
                        }
                        if id == self.config.root.id() {
                            rescan = true;
                        } else if let Some(folder) = file.filter(|file| file.mime_type == FOLDER) {
                            rescan |= self.config.root.drive_id().is_some()
                                || self.folder_in_scope(folder, deadline).await?;
                        }
                        continue;
                    }
                    let Some(file) = file else {
                        result.page.skipped.push(DocSkip {
                            id: Some(id),
                            reason: DocError::Invalid,
                        });
                        continue;
                    };
                    if file.mime_type == FOLDER {
                        // Moves and permission changes can affect descendants even
                        // when Drive emits an entry only for the folder.
                        let was_document = lookup(known, &id).await?.is_some();
                        if was_document {
                            result.page.changes.push(self.delete(&id));
                        }
                        rescan |= was_document || self.folder_in_scope(file, deadline).await?;
                    } else {
                        self.observe(&file, result, deadline, known).await?;
                    }
                }
                _ => result.page.skipped.push(DocSkip {
                    id: change.file_id.filter(|id| check_id(id).is_ok()),
                    reason: DocError::Invalid,
                }),
            }
        }
        position.feed = next;
        if rescan {
            position.begin_scan(self.config.root.id(), count, Vec::new())?;
        }
        result.page.more = more || rescan;
        Ok(())
    }

    async fn folder_in_scope(&self, mut folder: File, deadline: Instant) -> Result<bool> {
        if folder.id == self.config.root.id() {
            return Ok(true);
        }
        // A trashed folder can still carry its former parent in the feed.
        folder.trashed = false;
        Ok(matches!(
            self.path(&folder, deadline).await?,
            ScopePath::Present(_)
        ))
    }

    async fn observe(
        &self,
        file: &File,
        result: &mut DocumentListing,
        deadline: Instant,
        known: &mut Option<&mut dyn KnownDocumentLookup>,
    ) -> Result<()> {
        let item = match self.path(file, deadline).await? {
            ScopePath::Present(path) => self.make_ref(file, path),
            ScopePath::Absent => {
                if result.enumeration.is_none() && lookup(known, &file.id).await?.is_some() {
                    result.page.changes.push(self.delete(&file.id));
                }
                return Ok(());
            }
            ScopePath::Unrepresentable => Err(DocError::Invalid),
        };
        match item {
            Ok(mut item) => {
                match self.principals(&file.id, deadline).await {
                    Ok(principals) => item.read_principals = principals,
                    Err(DocError::Denied) => {
                        result.page.skipped.push(DocSkip {
                            id: Some(file.id.clone()),
                            reason: DocError::Denied,
                        });
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
                let previous = lookup(known, &file.id).await?;
                compare_item(previous, item, result);
            }
            Err(
                reason @ (DocError::Invalid
                | DocError::UnsupportedMedia
                | DocError::VersionChanged
                | DocError::TooLarge),
            ) => {
                result.page.skipped.push(DocSkip {
                    id: Some(file.id.clone()),
                    reason,
                });
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

async fn lookup(
    known: &mut Option<&mut dyn KnownDocumentLookup>,
    id: &str,
) -> Result<Option<KnownDocument>> {
    match known {
        Some(known) => known.lookup(id).await,
        None => Ok(None),
    }
}

fn page_digest(page: &FilePage) -> Result<String> {
    // The offset is meaningful only for the same sequence of entries. Hash
    // traversal fields, so ordinary content edits do not force a restart.
    let mut hash = Sha256::new();
    for row in &page.files {
        let entry = [
            &row["id"],
            &row["mimeType"],
            &row["parents"],
            &row["driveId"],
            &row["trashed"],
        ];
        let encoded = serde_json::to_vec(&entry).map_err(|_| DocError::Invalid)?;
        hash.update(encoded);
        hash.update(b"\n");
    }
    Ok(hex::encode(hash.finalize()))
}

fn compare_item(old: Option<KnownDocument>, item: DocumentRef, result: &mut DocumentListing) {
    let change = match old {
        Some(old) if old.path != item.path => DocChange::Moved {
            item,
            old_path: old.path,
        },
        Some(old) if old.principal_digest.is_some() => {
            let digest = principal_digest(&item.read_principals);
            let same_grants = old.principal_digest.as_deref() == Some(digest.as_str());
            if same_grants && old.version == item.version {
                if let Some(pass) = &mut result.enumeration {
                    pass.seen.push(item.id);
                }
                return;
            }
            if !same_grants && result.enumeration.is_none() {
                // A digest change can include revocations. Carry the full
                // current grants so the worker can reconcile authorization.
                DocChange::AccessChanged { item }
            } else {
                DocChange::Upsert { item }
            }
        }
        _ => DocChange::Upsert { item },
    };
    result.page.changes.push(change);
}

fn observations(result: &DocumentListing) -> usize {
    result.page.changes.len()
        + result.page.skipped.len()
        + result
            .enumeration
            .as_ref()
            .map_or(0, |pass| pass.seen.len())
}

fn finish(
    position: Position,
    mut result: DocumentListing,
    previous: Option<&Cursor>,
    max_items: usize,
) -> Result<DocumentListing> {
    let encoded = serde_json::to_string(&position).map_err(|_| DocError::Invalid)?;
    result.page.next_cursor = Some(Cursor::try_new(encoded)?);
    result.validate(previous, max_items)?;
    Ok(result)
}
