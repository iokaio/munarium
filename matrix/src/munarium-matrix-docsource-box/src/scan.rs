// SPDX-License-Identifier: Apache-2.0
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use chrono::{DateTime, Utc};
use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocSkip, DocumentListing,
    DocumentRef, DocumentSyncPage, EnumerationPass, KnownDocumentLookup, LogicalPath,
    PrincipalKind, ReadPrincipal, Result, MAX_CURSOR_BYTES,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use crate::{
    acl::{normalize, Grantee, SharedLink},
    media_type,
    paging::{marker_fits, Marker, Traversal},
    transport, valid_id, valid_sha1, BoxSource, METADATA_LIMIT,
};

const FOLDER_FIELDS: &str = "id,type,shared_link,path_collection,item_status,trashed_at";
// Box's owned_by field is a User (Mini) resource that includes login.
const FILE_FIELDS: &str = "id,type,name,size,modified_at,file_version,sha1,owned_by,shared_link,path_collection,item_status,trashed_at,is_accessible_via_shared_link";
const MAX_LISTING_WORK: usize = 32;
// Bound retained listing payloads independently of tree depth. A listing
// evicted from this cache is replayable using the cursor alone.
const MAX_CACHED_PAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct MarkerPage<T> {
    entries: Option<Vec<T>>,
    next_marker: Option<String>,
    total_count: Option<usize>,
}

impl<T> MarkerPage<T> {
    pub(crate) fn into_parts(self) -> Result<(Vec<T>, Option<String>)> {
        // A missing collection cannot support a complete inventory or ACL.
        let entries = self.entries.ok_or(DocError::Invalid)?;
        // Offset responses carry total_count. Refuse one that could silently
        // truncate a folder or a set of read grants.
        if self.total_count.is_some_and(|count| count > entries.len())
            && self.next_marker.as_deref().is_none_or(str::is_empty)
        {
            return Err(DocError::Invalid);
        }
        Ok((entries, self.next_marker))
    }
}

#[derive(Deserialize)]
struct Events {
    entries: Option<Vec<Value>>,
    chunk_size: Option<usize>,
    next_stream_position: Option<StreamPosition>,
}

#[derive(Deserialize)]
struct Event {
    event_type: Option<String>,
    source: Option<EventSource>,
}

#[derive(Deserialize)]
struct EventSource {
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StreamPosition {
    Text(String),
    Integer(i64),
}

impl From<StreamPosition> for String {
    fn from(position: StreamPosition) -> Self {
        match position {
            StreamPosition::Text(value) => value,
            StreamPosition::Integer(value) => value.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct Folder {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
    path_collection: Option<PathCollection>,
    shared_link: Option<SharedLink>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    path_collection: Option<PathCollection>,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
    size: Option<u64>,
    modified_at: Option<DateTime<Utc>>,
    sha1: Option<String>,
    file_version: Option<FileVersion>,
    owned_by: Option<Grantee>,
    shared_link: Option<SharedLink>,
    is_accessible_via_shared_link: Option<bool>,
}

#[derive(Deserialize)]
struct FileVersion {
    id: String,
    sha1: Option<String>,
}

#[derive(Deserialize)]
struct PathCollection {
    total_count: Option<usize>,
    entries: Option<Vec<PathFolder>>,
}

#[derive(Deserialize)]
struct PathFolder {
    id: String,
    name: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

impl PathCollection {
    fn folders(&self) -> Result<&[PathFolder]> {
        let entries = self.entries.as_deref().ok_or(DocError::Invalid)?;
        let mut seen = BTreeSet::new();
        if self.total_count.is_some_and(|count| count != entries.len())
            || entries.iter().any(|entry| {
                entry.kind != "folder" || !valid_id(&entry.id) || !seen.insert(&entry.id)
            })
        {
            return Err(DocError::Invalid);
        }
        Ok(entries)
    }
}

#[derive(Deserialize)]
struct FileScope {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    path_collection: Option<PathCollection>,
    item_status: Option<String>,
    trashed_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize)]
struct State {
    scope: String,
    position: Option<String>,
    reconciled_at: Option<DateTime<Utc>>,
    scan: Option<Scan>,
}

impl State {
    fn from_cursor(scope: &str, cursor: Option<&Cursor>) -> Result<Self> {
        let Some(cursor) = cursor else {
            return Ok(Self {
                scope: scope.to_owned(),
                position: None,
                reconciled_at: None,
                scan: None,
            });
        };
        cursor.validate()?;
        let state: Self = serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if state.scope != scope {
            return Err(DocError::OutOfScope);
        }
        if let Some(scan) = &state.scan {
            scan.traversal.validate_depth()?;
        }
        Ok(state)
    }

    fn encode(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|_| DocError::Invalid)
    }

    fn cursor(&self) -> Result<Cursor> {
        Cursor::try_new(self.encode()?)
    }

    fn due(&self, interval: Duration) -> bool {
        self.reconciled_at
            .is_none_or(|last| (Utc::now() - last).to_std().unwrap_or_default() >= interval)
    }

    fn traversing(&self) -> bool {
        self.scan
            .as_ref()
            .is_some_and(|scan| !scan.traversal.is_empty())
    }

    fn fit_markers(&mut self, roots: &[String]) -> Result<()> {
        if self
            .position
            .as_deref()
            .is_some_and(|position| !marker_fits(position))
        {
            self.position = None;
        }
        if let Some(scan) = &mut self.scan {
            scan.incomplete |= scan.traversal.recover_overlong_marker(roots);
        }
        let excess = self.encode()?.len().saturating_sub(MAX_CURSOR_BYTES);
        if excess > 0 {
            let scan = self.scan.as_mut().ok_or(DocError::TooLarge)?;
            scan.traversal.discard_suffix_for_size(roots, excess)?;
            scan.incomplete = true;
            // Settling the traversal can add the next root frame.
            self.cursor()?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Scan {
    pass_id: Uuid,
    first: bool,
    traversal: Traversal,
    incomplete: bool,
}

impl Scan {
    fn start(roots: &[String]) -> Self {
        Self {
            pass_id: Uuid::new_v4(),
            first: true,
            traversal: Traversal::start(roots),
            incomplete: false,
        }
    }
}

#[derive(Default)]
pub(crate) struct FolderCache {
    pass: Option<Uuid>,
    ancestors: Vec<(String, Vec<ReadPrincipal>)>,
    pages: BTreeMap<String, CachedPage>,
}

impl FolderCache {
    fn select_pass(&mut self, pass: Uuid) {
        if self.pass != Some(pass) {
            self.ancestors.clear();
            self.pages.clear();
            self.pass = Some(pass);
        }
    }

    fn take_page(&mut self, chain: &[String], id: &str) -> Option<CachedPage> {
        self.pages.retain(|folder, _| chain.contains(folder));
        self.pages.remove(id)
    }

    fn keep_page(&mut self, id: String, page: CachedPage) {
        let already_cached: usize = self.pages.values().map(|page| page.body.len()).sum();
        if already_cached + page.body.len() <= MAX_CACHED_PAGE_BYTES {
            self.pages.insert(id, page);
        }
    }
}

struct FolderPage {
    entries: Vec<Value>,
    next_marker: Option<String>,
}

impl FolderPage {
    fn parse(body: &[u8]) -> Result<Self> {
        let page: MarkerPage<Value> =
            serde_json::from_slice(body).map_err(|_| DocError::Invalid)?;
        let (entries, next_marker) = page.into_parts()?;
        Ok(Self {
            entries,
            next_marker,
        })
    }
}

struct CachedPage {
    token: Option<String>,
    limit: usize,
    body: Box<[u8]>,
}

enum Observation {
    File {
        id: String,
        item: Result<DocumentRef>,
    },
    UnsupportedLink(String),
    Uncertain(DocSkip),
    FolderRestarted,
}

fn observed_id(entry: &Value) -> Option<String> {
    let id = entry.get("id")?.as_str().filter(|id| valid_id(id))?;
    match entry.get("type")?.as_str()? {
        "file" => Some(id.to_owned()),
        "folder" => Some(format!("folder:{id}")),
        "web_link" => Some(format!("web_link:{id}")),
        _ => None,
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| DocError::Invalid)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn listing_signature(entries: &[Value]) -> Result<String> {
    let order: Vec<_> = entries
        .iter()
        .map(|entry| (entry.get("type"), entry.get("id")))
        .collect();
    fingerprint(&order)
}

impl BoxSource {
    pub(crate) async fn verify_file_scope(&self, id: &str, deadline: Instant) -> Result<()> {
        let file: FileScope = self
            .json(
                &format!("files/{id}"),
                &[("fields", "id,type,path_collection,item_status,trashed_at")],
                deadline,
            )
            .await?;
        if file.id != id
            || file.kind != "file"
            || file.item_status.as_deref() != Some("active")
            || file.trashed_at.is_some()
            || !file
                .path_collection
                .ok_or(DocError::OutOfScope)?
                .folders()?
                .iter()
                .any(|item| self.config.folder_ids.contains(&item.id))
        {
            return Err(DocError::OutOfScope);
        }
        Ok(())
    }

    pub(crate) async fn listing(
        &self,
        cursor: Option<&Cursor>,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<DocumentSyncPage> {
        let mut state = State::from_cursor(&self.scope, cursor)?;
        let resuming = state.traversing();
        state.fit_markers(&self.config.folder_ids)?;
        let mut page = ChangePage {
            changes: Vec::new(),
            skipped: Vec::new(),
            next_cursor: None,
            more: false,
        };
        if state.scan.is_none() {
            page.changes = self
                .poll_events(&mut state, max_items, known, deadline)
                .await?;
        } else if !resuming && state.due(self.reconcile_interval) {
            self.start_baseline(&mut state, deadline).await?;
        }
        // A feed page with confirmed removals commits before the pass opens.
        let (enumeration, retiring_skips) =
            if page.changes.is_empty() && (resuming || state.traversing()) {
                let (pass, retiring_skips) = self
                    .scan_pass_page(&mut state, &mut page, max_items, known, deadline)
                    .await?;
                if !state.traversing() {
                    // The worker closes either kind of terminal page. Retain an
                    // empty traversal only to schedule the incomplete pass retry.
                    state.reconciled_at = Some(Utc::now());
                    if pass.complete {
                        state.scan = None;
                    }
                }
                (Some(pass), retiring_skips)
            } else {
                (None, Vec::new())
            };
        page.next_cursor = Some(state.cursor()?);
        page.more = state.traversing();
        let mut listing = DocumentSyncPage::from(DocumentListing { page, enumeration });
        for index in retiring_skips {
            listing = listing.retiring_skip(index, self.scope.as_str());
        }
        listing.validate(cursor, max_items)?;
        Ok(listing)
    }

    async fn scan_pass_page(
        &self,
        state: &mut State,
        page: &mut ChangePage,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<(EnumerationPass, Vec<usize>)> {
        let mut retiring_skips = Vec::new();
        let mut seen = Vec::new();
        let mut ids = BTreeSet::new();
        let scan = state.scan.as_mut().ok_or(DocError::Invalid)?;
        let first = std::mem::replace(&mut scan.first, false);
        let mut cache = self.folder_cache.lock().await;
        cache.select_pass(scan.pass_id);
        // Folder-only pages can advance the stack without producing an item.
        for _ in 0..8 {
            if !state.traversing() || !ids.is_empty() {
                break;
            }
            let scan = state.scan.as_mut().ok_or(DocError::Invalid)?;
            let observations = self
                .scan_page(&mut scan.traversal, &mut cache, max_items, deadline)
                .await?;
            for observation in observations {
                let (id, item, verified_file) = match observation {
                    Observation::File { id, item } => (Some(id), item, true),
                    Observation::UnsupportedLink(id) => {
                        (Some(id), Err(DocError::UnsupportedMedia), false)
                    }
                    Observation::Uncertain(skip) => {
                        scan.incomplete = true;
                        (skip.id, Err(skip.reason), false)
                    }
                    Observation::FolderRestarted => {
                        scan.incomplete = true;
                        continue;
                    }
                };
                let Some(id) = id else {
                    // There is no trustworthy item ID for a skip. Keep other
                    // observations, but prevent this pass from inferring omissions.
                    scan.incomplete = true;
                    continue;
                };
                if !ids.insert(id.clone()) {
                    scan.incomplete = true;
                    continue;
                }
                match item {
                    Ok(item) => match change_for(known, item).await? {
                        Some(change) => page.changes.push(change),
                        None => seen.push(id),
                    },
                    Err(reason) => {
                        if verified_file && reason == DocError::Invalid {
                            retiring_skips.push(page.skipped.len());
                        }
                        page.skipped.push(DocSkip {
                            id: Some(id),
                            reason,
                        });
                    }
                }
            }
            state.fit_markers(&self.config.folder_ids)?;
        }
        let scan = state.scan.as_mut().ok_or(DocError::Invalid)?;
        let pass = EnumerationPass {
            id: scan.pass_id.to_string(),
            scope: self.scope.clone(),
            first,
            complete: scan.traversal.is_empty() && !scan.incomplete,
            seen,
        };
        Ok((pass, retiring_skips))
    }

    async fn poll_events(
        &self,
        state: &mut State,
        max_items: usize,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<Vec<DocChange>> {
        let mut changes = Vec::new();
        if let (Some(position), Some(_)) = (&state.position, state.reconciled_at) {
            let limit = max_items.min(100);
            if let Some(events) = self.events(position, limit, deadline).await? {
                let entries = events.entries.unwrap_or_default();
                if entries.len() > limit {
                    return Err(DocError::Invalid);
                }
                let activity =
                    !entries.is_empty() || events.chunk_size.is_some_and(|size| size > 0);
                if !activity {
                    if let Some(position) = events.next_stream_position {
                        state.position = Some(position.into());
                    }
                    if state.due(self.reconcile_interval) {
                        state.scan = Some(Scan::start(&self.config.folder_ids));
                    }
                    state.fit_markers(&self.config.folder_ids)?;
                    return Ok(changes);
                }
                changes = self
                    .confirmed_trash_events(entries, known, deadline)
                    .await?;
            }
        } else if !state.due(self.reconcile_interval) {
            // A missing or over-budget advisory position needs a new baseline
            // on schedule, even when the source cannot safely poll the feed.
            return Ok(changes);
        }
        // Start a new baseline after activity or a rejected stream position.
        // The baseline covers the backlog beyond the sampled event chunk.
        self.start_baseline(state, deadline).await?;
        Ok(changes)
    }

    async fn start_baseline(&self, state: &mut State, deadline: Instant) -> Result<()> {
        state.position = self.events_tip(deadline).await?;
        state.scan = Some(Scan::start(&self.config.folder_ids));
        state.fit_markers(&self.config.folder_ids)
    }

    async fn confirmed_trash_events(
        &self,
        entries: Vec<Value>,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<Vec<DocChange>> {
        let mut changes = Vec::new();
        let mut ids = BTreeSet::new();
        for entry in entries {
            let Ok(Event {
                event_type: Some(kind),
                source: Some(source),
            }) = serde_json::from_value(entry)
            else {
                continue;
            };
            let Some(id) = source.id else { continue };
            if kind != "ITEM_TRASH"
                || source.kind.as_deref() != Some("file")
                || !valid_id(&id)
                || !ids.insert(id.clone())
                || known.lookup(&id).await?.is_none()
            {
                continue;
            }
            let response = self
                .get(
                    &format!("files/{id}/trash"),
                    &[("fields", "id,type,item_status")],
                    deadline,
                )
                .await?;
            // User events can arrive after a restore, and the identity may
            // lack trash access. A completed scan can resolve those cases.
            if matches!(
                response.status(),
                StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
            ) {
                continue;
            }
            let file: FileScope = transport::json(response, METADATA_LIMIT).await?;
            if file.id == id
                && file.kind == "file"
                && file.item_status.as_deref() == Some("trashed")
            {
                changes.push(DocChange::Delete {
                    id,
                    scope: self.scope.clone(),
                });
            }
        }
        Ok(changes)
    }

    async fn events_tip(&self, deadline: Instant) -> Result<Option<String>> {
        let event_page = self
            .events("now", 100, deadline)
            .await?
            .ok_or(DocError::Invalid)?;
        Ok(event_page.next_stream_position.map(Into::into))
    }

    async fn events(
        &self,
        position: &str,
        limit: usize,
        deadline: Instant,
    ) -> Result<Option<Events>> {
        let response = self
            .get(
                "events",
                &[
                    ("stream_type", "changes"),
                    ("stream_position", position),
                    ("limit", &limit.to_string()),
                ],
                deadline,
            )
            .await?;
        if response.status() == StatusCode::BAD_REQUEST {
            return if transport::rejects_parameter(response, "stream_position").await? {
                Ok(None)
            } else {
                Err(DocError::Invalid)
            };
        }
        transport::json(response, METADATA_LIMIT).await.map(Some)
    }

    async fn scan_page(
        &self,
        traversal: &mut Traversal,
        cache: &mut FolderCache,
        max_items: usize,
        deadline: Instant,
    ) -> Result<Vec<Observation>> {
        let frame = traversal.current()?.clone();
        let chain = traversal.chain();
        let inherited = self.folder_grants(&chain, cache, deadline).await?;
        let (mut token, mut offset, limit, replay_signature) = match frame.marker {
            Marker::Page(token) => (token, 0, max_items.min(1000), None),
            Marker::Within {
                token,
                offset,
                limit,
                signature,
            } => (token, offset, limit, Some(signature)),
            Marker::Complete => return Err(DocError::Invalid),
        };
        let mut body = match cache.take_page(&chain, &frame.id) {
            Some(cached)
                if replay_signature.is_some() && cached.token == token && cached.limit == limit =>
            {
                Some(cached.body)
            }
            _ => {
                self.folder_page(&frame.id, token.as_deref(), limit, deadline)
                    .await?
            }
        };
        let mut page = body.as_deref().map(FolderPage::parse).transpose()?;
        let mut observations = Vec::new();
        let changed = match (&page, replay_signature) {
            (Some(page), Some(signature)) => listing_signature(&page.entries)? != signature,
            _ => false,
        };
        if changed || page.is_none() {
            observations.push(Observation::FolderRestarted);
            if !traversal.restart_current(&self.config.folder_ids)? {
                return Ok(observations);
            }
            if token.take().is_some() {
                body = self.folder_page(&frame.id, None, limit, deadline).await?;
                page = body.as_deref().map(FolderPage::parse).transpose()?;
            }
            offset = 0;
        }
        let page = page.ok_or(DocError::Invalid)?;
        let entries = &page.entries;
        if entries.len() > limit || offset > entries.len() {
            return Err(DocError::Invalid);
        }
        let count = entries.len();
        let mut visited = offset;
        let mut child = None;
        for raw in entries
            .iter()
            .skip(offset)
            .take(max_items.min(MAX_LISTING_WORK))
        {
            visited += 1;
            let id = observed_id(raw);
            let Ok(entry) = Entry::deserialize(raw) else {
                observations.push(Observation::Uncertain(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            };
            let scope_ok = match entry.path_collection.as_ref() {
                Some(path) => path.folders().is_ok_and(|folders| {
                    folders.len() >= chain.len()
                        && folders[folders.len() - chain.len()..]
                            .iter()
                            .map(|parent| &parent.id)
                            .eq(&chain)
                }),
                None => entry.kind != "file" || chain.len() == 1,
            };
            if !valid_id(&entry.id)
                || !scope_ok
                || entry.item_status.as_deref() != Some("active")
                || entry.trashed_at.is_some()
            {
                observations.push(Observation::Uncertain(DocSkip {
                    id,
                    reason: DocError::Invalid,
                }));
                continue;
            }
            match entry.kind.as_str() {
                "folder" => {
                    if let Err(reason) = traversal.check_child(&entry.id, &self.config.folder_ids) {
                        observations.push(Observation::Uncertain(DocSkip { id, reason }));
                        continue;
                    }
                    child = Some(entry.id);
                    break;
                }
                "web_link" => observations.push(Observation::UnsupportedLink(format!(
                    "web_link:{}",
                    entry.id
                ))),
                "file" => {
                    observations.push(Observation::File {
                        id: entry.id.clone(),
                        item: self.document(entry, &chain, &inherited, deadline).await?,
                    });
                }
                _ => observations.push(Observation::Uncertain(DocSkip {
                    id,
                    reason: DocError::Invalid,
                })),
            }
        }
        let marker = if visited < count {
            let marker = Marker::Within {
                token: token.clone(),
                offset: visited,
                limit,
                signature: listing_signature(entries)?,
            };
            cache.keep_page(
                frame.id,
                CachedPage {
                    token,
                    limit,
                    body: body.ok_or(DocError::Invalid)?,
                },
            );
            marker
        } else {
            Marker::next(token, page.next_marker)?
        };
        traversal.advance(marker, child, &self.config.folder_ids)?;
        Ok(observations)
    }

    // None denotes Box explicitly rejecting the supplied marker.
    async fn folder_page(
        &self,
        id: &str,
        marker: Option<&str>,
        limit: usize,
        deadline: Instant,
    ) -> Result<Option<Box<[u8]>>> {
        let page_size = limit.to_string();
        let mut query = vec![
            ("usemarker", "true"),
            ("limit", &page_size),
            ("fields", FILE_FIELDS),
        ];
        if let Some(marker) = marker {
            query.push(("marker", marker));
        }
        let response = self
            .get(&format!("folders/{id}/items"), &query, deadline)
            .await?;
        if marker.is_some() && response.status() == StatusCode::BAD_REQUEST {
            return if transport::rejects_parameter(response, "marker").await? {
                Ok(None)
            } else {
                Err(DocError::Invalid)
            };
        }
        if response.status() != StatusCode::OK {
            return Err(transport::status_error(response.status()));
        }
        let body = transport::bytes(response, METADATA_LIMIT).await?;
        Ok(Some(body.into_boxed_slice()))
    }

    async fn folder_grants(
        &self,
        chain: &[String],
        cache: &mut FolderCache,
        deadline: Instant,
    ) -> Result<Vec<ReadPrincipal>> {
        let root = chain.first().ok_or(DocError::Invalid)?;
        if !self.config.folder_ids.contains(root) || !chain.iter().all(|id| valid_id(id)) {
            return Err(DocError::OutOfScope);
        }
        let shared = chain
            .iter()
            .zip(&cache.ancestors)
            .take_while(|(id, (cached, _))| *id == cached)
            .count();
        cache.ancestors.truncate(shared);
        for (index, id) in chain.iter().enumerate().skip(shared) {
            let folder: Folder = self
                .json(
                    &format!("folders/{id}"),
                    &[("fields", FOLDER_FIELDS)],
                    deadline,
                )
                .await?;
            let ancestors = match &folder.path_collection {
                Some(path) => path.folders()?,
                None if id == "0" => &[],
                None => return Err(DocError::OutOfScope),
            };
            let ids = &chain[..index];
            let prefix = ancestors
                .len()
                .checked_sub(ids.len())
                .ok_or(DocError::OutOfScope)?;
            if folder.id != *id
                || folder.kind != "folder"
                || folder.item_status.as_deref() != Some("active")
                || folder.trashed_at.is_some()
                || !ancestors[prefix..].iter().map(|entry| &entry.id).eq(ids)
                || ancestors[..prefix]
                    .iter()
                    .any(|entry| self.config.folder_ids.contains(&entry.id))
            {
                return Err(DocError::OutOfScope);
            }
            let mut grants = self.collaborators("folder", id, deadline).await?;
            grants.extend(folder.shared_link.and_then(|link| link.principal()));
            cache.ancestors.push((id.clone(), grants));
        }
        Ok(cache
            .ancestors
            .iter()
            .flat_map(|(_, grants)| grants.iter().cloned())
            .collect())
    }

    // The inner error describes an individual unsupported item. A failed
    // vendor read or incomplete ACL is an outer error and rolls back the page.
    async fn document(
        &self,
        entry: Entry,
        chain: &[String],
        inherited: &[ReadPrincipal],
        deadline: Instant,
    ) -> Result<Result<DocumentRef>> {
        let parents = match &entry.path_collection {
            Some(path) => {
                let parents = path.folders()?;
                &parents[parents.len() - chain.len() + 1..]
            }
            None if chain.len() == 1 => &[],
            None => return Ok(Err(DocError::Invalid)),
        };
        let Some(name) = entry.name.as_deref() else {
            return Ok(Err(DocError::Invalid));
        };
        let names = parents
            .iter()
            .map(|parent| parent.name.as_deref().unwrap_or_default());
        let prefix = (self.config.folder_ids.len() > 1).then_some(chain[0].as_str());
        let parts = prefix.into_iter().chain(names).chain(std::iter::once(name));
        let mut path = String::new();
        for part in parts {
            if part.contains('/') || part.is_empty() {
                return Ok(Err(DocError::Invalid));
            }
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
        }
        let path = match LogicalPath::new(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let media = match media_type(path.as_str()) {
            Ok(media) => media,
            Err(error) => return Ok(Err(error)),
        };
        let Some(version) = entry.file_version.as_ref() else {
            return Ok(Err(DocError::Invalid));
        };
        let hash = version
            .sha1
            .as_deref()
            .or(entry.sha1.as_deref())
            .filter(|sha| valid_sha1(sha));
        let (Some(hash), Some(modified_at)) = (hash, entry.modified_at) else {
            return Ok(Err(DocError::Invalid));
        };
        if !valid_id(&version.id)
            || entry
                .sha1
                .as_deref()
                .is_some_and(|sha| !sha.eq_ignore_ascii_case(hash))
        {
            return Ok(Err(DocError::Invalid));
        }
        let mut grants = self.collaborators("file", &entry.id, deadline).await?;
        grants.extend(entry.owned_by.and_then(Grantee::principal));
        grants.extend(
            inherited
                .iter()
                .filter(|grant| {
                    grant.kind != PrincipalKind::Link
                        || entry.is_accessible_via_shared_link == Some(true)
                })
                .cloned(),
        );
        grants.extend(entry.shared_link.and_then(|link| link.principal()));
        normalize(&mut grants);
        Ok(Ok(DocumentRef {
            id: entry.id,
            scope: self.scope.clone(),
            path,
            version: format!("{}:{}", version.id, hash.to_ascii_lowercase()),
            size: entry.size,
            media_type: media.to_owned(),
            modified_at,
            read_principals: grants,
            export_media_type: None,
        }))
    }
}

async fn change_for(
    known: &mut dyn KnownDocumentLookup,
    item: DocumentRef,
) -> Result<Option<DocChange>> {
    let Some(previous) = known.lookup(&item.id).await? else {
        return Ok(Some(DocChange::Upsert { item }));
    };
    if previous.path != item.path {
        return Ok(Some(DocChange::Moved {
            item,
            old_path: previous.path,
        }));
    }
    match previous.principal_digest {
        Some(digest) if digest != principal_digest(&item.read_principals) => {
            Ok(Some(DocChange::AccessChanged { item }))
        }
        Some(_) if previous.version == item.version => Ok(None),
        _ => Ok(Some(DocChange::Upsert { item })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_overflow_discards_only_the_deepest_frames_without_restarting_ancestors() {
        let roots = vec!["100".into()];
        let mut state = State::from_cursor("box-test", None).unwrap();
        state.position = Some("position".into());
        let mut scan = Scan::start(&roots);
        for id in 101..200 {
            let token = (id < 177).then(|| format!("opaque/{}=", "a".repeat(700)));
            assert!(token.as_deref().is_none_or(marker_fits));
            scan.traversal
                .advance(
                    Marker::Within {
                        token,
                        offset: 1,
                        limit: 1000,
                        signature: "a".repeat(64),
                    },
                    Some(id.to_string()),
                    &roots,
                )
                .unwrap();
        }
        state.scan = Some(scan);
        let original = serde_json::to_value(&state).unwrap();
        let original_stack = original["scan"]["traversal"]["stack"].as_array().unwrap();
        assert_eq!(state.cursor(), Err(DocError::TooLarge));
        state.fit_markers(&roots).unwrap();
        let cursor = state.cursor().unwrap();
        assert!(cursor.as_str().len() <= MAX_CURSOR_BYTES);
        let resumed = State::from_cursor("box-test", Some(&cursor)).unwrap();
        let encoded = serde_json::to_value(&resumed).unwrap();
        let retained = encoded["scan"]["traversal"]["stack"].as_array().unwrap();
        assert!(
            retained.as_slice() == &original_stack[..retained.len()],
            "overflow rewrote a retained paging frame"
        );
        assert!(
            cursor.as_str().len() + original_stack[retained.len()].to_string().len() + 1
                > MAX_CURSOR_BYTES
        );
        let scan = resumed.scan.unwrap();
        assert!(scan.incomplete && (77..100).contains(&scan.traversal.chain().len()));
        assert!(matches!(
            scan.traversal.current().unwrap().marker,
            Marker::Within {
                token: None,
                offset: 1,
                ..
            }
        ));
        assert_eq!(resumed.position.as_deref(), Some("position"));
    }

    #[test]
    fn rejects_an_overdeep_checkpoint_before_it_can_discard_an_overlong_marker() {
        let roots = vec!["100".into()];
        let mut state = State::from_cursor("box-test", None).unwrap();
        let mut scan = Scan::start(&roots);
        for id in 101..=200 {
            let token = (id == 101).then(|| "a".repeat(8200));
            scan.traversal
                .advance(Marker::Page(token), Some(id.to_string()), &roots)
                .unwrap();
        }
        state.scan = Some(scan);
        let cursor = state.cursor().unwrap();
        assert!(matches!(
            State::from_cursor("box-test", Some(&cursor)),
            Err(DocError::TooLarge)
        ));
    }

    #[test]
    fn rejects_a_checkpoint_if_the_next_root_pushed_after_pruning_does_not_fit() {
        let roots = vec!["1".into(), "9".repeat(32)];
        let mut state = State::from_cursor("box-test", None).unwrap();
        state.scan = Some(Scan::start(&roots));
        // Pad the scope to exercise the exact boundary. Real Box scope IDs
        // are bounded, leaving ample room for a single root frame.
        let padding = MAX_CURSOR_BYTES - state.cursor().unwrap().as_str().len() - 4;
        state.scope.push_str(&"a".repeat(padding));
        assert!(state.cursor().is_ok());
        state
            .scan
            .as_mut()
            .unwrap()
            .traversal
            .advance(
                Marker::Within {
                    token: None,
                    offset: 1,
                    limit: 1000,
                    signature: "a".repeat(64),
                },
                None,
                &roots,
            )
            .unwrap();
        assert_eq!(state.cursor(), Err(DocError::TooLarge));
        assert_eq!(state.fit_markers(&roots), Err(DocError::TooLarge));
        let scan = state.scan.unwrap();
        assert_eq!(scan.traversal.current().unwrap().id, roots[1]);
    }

    #[test]
    fn cache_caps_retained_raw_pages_and_reuses_freed_space() {
        let mut cache = FolderCache::default();
        let page = |size| CachedPage {
            token: None,
            limit: 1000,
            body: vec![b' '; size].into_boxed_slice(),
        };
        let page_size = METADATA_LIMIT as usize;
        cache.keep_page("100".into(), page(page_size));
        cache.keep_page("101".into(), page(page_size));
        cache.keep_page("102".into(), page(1));
        assert_eq!(cache.pages.len(), 2);
        assert!(!cache.pages.contains_key("102"));
        let chain = ["100".into(), "101".into(), "102".into()];
        assert_eq!(
            cache.take_page(&chain, "100").unwrap().body.len(),
            page_size
        );
        cache.keep_page("102".into(), page(1));
        assert_eq!(cache.pages.len(), 2);
        assert_eq!(cache.take_page(&chain, "102").unwrap().body.len(), 1);
    }
}
