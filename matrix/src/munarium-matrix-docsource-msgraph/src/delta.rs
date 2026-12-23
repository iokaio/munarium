// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use munarium_matrix_docsource::{
    principal_digest, ChangePage, Cursor, DocChange, DocError, DocLimits, DocSkip, DocumentListing,
    DocumentRef, DocumentSyncPage, EnumerationPass, KnownDocument, KnownDocumentLookup,
    LogicalPath, Result,
};
use reqwest::{header::LOCATION, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

use crate::{
    fingerprint, http,
    model::{Collection, DriveItem},
    valid_component, Continuation, Folder, GraphSource, Scope,
};

const CURSOR_VERSION: u8 = 3;
const GRAPH_PAGE_SIZE: &str = "100";
const ITEM_READS_PER_PAGE: usize = 32;
const MAX_FOLDER_DEPTH: usize = 128;
const MAX_RESTARTS: usize = 3;

#[derive(Serialize, Deserialize)]
struct State {
    version: u8,
    binding: String,
    links: BTreeMap<String, Option<String>>,
    inventory: Option<Inventory>,
    work: Option<DriveWork>,
    pass: Option<Uuid>,
    #[serde(default)]
    recovery: Recovery,
}

#[derive(Default, Serialize, Deserialize)]
struct Recovery {
    restarts: usize,
    confirmed_gone: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    moved_out: BTreeSet<String>,
}

impl Recovery {
    fn contains_moved_out<'a>(
        &self,
        drive: &str,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<bool> {
        if !self.moved_out.is_empty() {
            for id in ids {
                if self.moved_out.contains(&fingerprint(&(drive, id))?) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Inventory {
    next: Option<String>,
    ids: BTreeSet<String>,
    cycle: LinkCycle,
}

#[derive(Serialize, Deserialize)]
struct DriveWork {
    drive: String,
    position: PageOffset,
    folders: Vec<FolderPosition>,
    cycle: LinkCycle,
    #[serde(default)]
    inspecting_move: bool,
}

impl DriveWork {
    fn new(drive: String) -> Self {
        Self {
            drive,
            position: PageOffset::default(),
            folders: Vec::new(),
            cycle: LinkCycle::default(),
            inspecting_move: false,
        }
    }

    fn valid_traversal(&self, active_pass: bool, folder_scoped: bool) -> bool {
        if self.inspecting_move {
            active_pass && folder_scoped && !self.folders.is_empty()
        } else {
            !active_pass || self.folders.is_empty()
        }
    }

    fn inspecting_root_key(&self) -> Result<Option<String>> {
        if self.inspecting_move {
            let root = self.folders.first().ok_or(DocError::Invalid)?;
            Ok(Some(fingerprint(&(&self.drive, &root.id))?))
        } else {
            Ok(None)
        }
    }
}

// A bounded cycle check over pagination positions.
#[derive(Default, Serialize, Deserialize)]
struct LinkCycle {
    anchor: String,
    span: u64,
    limit: u64,
}

impl LinkCycle {
    fn advance(&mut self, current: &Url, next: &Url) -> Result<()> {
        if self.span == self.limit {
            self.anchor = fingerprint(&current.as_str())?;
            self.limit = self.limit.saturating_mul(2).max(1);
            self.span = 0;
        }
        if current == next || self.anchor == fingerprint(&next.as_str())? {
            return Err(DocError::Invalid);
        }
        self.span = self.span.saturating_add(1);
        Ok(())
    }
}

// Replay the vendor page if Matrix's budget only covered a prefix. The
// fingerprint detects drift before the offset can skip any changed entries.
#[derive(Default, Serialize, Deserialize)]
struct PageOffset {
    index: usize,
    fingerprint: Option<String>,
}

impl PageOffset {
    fn resume(&mut self, entries: &[Entry]) -> Result<bool> {
        let actual = fingerprint(&entries)?;
        if self.index > entries.len()
            || self
                .fingerprint
                .as_ref()
                .is_some_and(|previous| previous != &actual)
        {
            return Ok(false);
        }
        self.fingerprint = Some(actual);
        Ok(true)
    }
}

#[derive(Serialize, Deserialize)]
struct FolderPosition {
    id: String,
    next: Option<String>,
    offset: PageOffset,
    cycle: LinkCycle,
}

impl FolderPosition {
    fn new(id: String) -> Self {
        Self {
            id,
            next: None,
            offset: PageOffset::default(),
            cycle: LinkCycle::default(),
        }
    }
}

#[derive(Serialize)]
struct Entry {
    id: String,
    kind: EntryKind,
    version: Option<String>,
    content_tag: Option<String>,
    name: Option<String>,
    parent: Option<String>,
}

#[derive(Serialize)]
enum EntryKind {
    File,
    Folder,
    Deleted { folder: bool, file: bool },
}

fn entries(drive: &str, page: Vec<DriveItem>) -> Result<Vec<Entry>> {
    let mut latest = BTreeMap::new();
    for item in page {
        if !valid_component(&item.id) {
            return Err(DocError::Invalid);
        }
        if item
            .parent_reference
            .as_ref()
            .and_then(|parent| parent.drive_id.as_deref())
            .is_some_and(|id| id != drive)
        {
            return Err(DocError::OutOfScope);
        }
        let entry = if item.deleted.is_some() {
            Some(EntryKind::Deleted {
                folder: item.folder.is_some(),
                file: item.file.is_some(),
            })
        } else if item.root.is_some() {
            None
        } else if item.folder.is_some() && item.remote_item.is_none() && item.package.is_none() {
            Some(EntryKind::Folder)
        } else {
            Some(EntryKind::File)
        };
        let id = item.id.clone();
        let version = item.version().ok().map(str::to_owned);
        latest.insert(
            id,
            entry.map(|kind| Entry {
                id: item.id,
                kind,
                version,
                content_tag: item.ctag,
                name: item.name,
                parent: item.parent_reference.and_then(|parent| parent.id),
            }),
        );
    }
    Ok(latest.into_values().flatten().collect())
}

struct Listing<'a> {
    known: &'a mut dyn KnownDocumentLookup,
    limits: DocLimits,
    pass: bool,
    continuing_pass: bool,
    observed: BTreeSet<String>,
    changes: Vec<DocChange>,
    skips: Vec<DocSkip>,
    seen: Vec<String>,
    deadline: Instant,
    defer_at: Instant,
    work_count: usize,
}

impl Listing<'_> {
    fn can_read(&self) -> bool {
        self.changes.len() + self.skips.len() + self.seen.len() < self.limits.max_items
            && self.work_count < ITEM_READS_PER_PAGE
            && (self.work_count == 0 || Instant::now() < self.defer_at)
    }

    async fn has_visit(&mut self, item_id: &str) -> Result<bool> {
        if self.observed.contains(item_id) {
            return Ok(true);
        }
        if !self.continuing_pass {
            return Ok(false);
        }
        match self.known.visited_in_active_pass(item_id).await {
            // Only present items can carry a committed visit mark. Presence
            // alone cannot establish whether an item was visited in this pass.
            Err(DocError::Unavailable) if self.known.lookup(item_id).await?.is_none() => Ok(false),
            result => result,
        }
    }

    fn clear(&mut self) {
        // The worker lookup still refers to the input pass until the
        // replacement's opening page commits.
        self.continuing_pass = false;
        self.observed.clear();
        self.changes.clear();
        self.skips.clear();
        self.seen.clear();
        self.work_count = 0;
    }
}

enum Progress {
    More,
    Done,
    Restart(Restart),
}

enum Restart {
    Scan(Option<String>),
    Tombstone(String),
    MoveOut(String),
}

impl State {
    fn cursor(&self) -> Result<Cursor> {
        Cursor::try_new(serde_json::to_string(self).map_err(|_| DocError::Invalid)?)
    }

    fn baseline(binding: &str) -> Self {
        Self {
            version: CURSOR_VERSION,
            binding: binding.to_owned(),
            links: BTreeMap::new(),
            inventory: None,
            work: None,
            pass: Some(Uuid::new_v4()),
            recovery: Recovery::default(),
        }
    }

    fn valid_recovery(&self) -> bool {
        let recovery = &self.recovery;
        recovery.restarts <= MAX_RESTARTS
            && recovery.confirmed_gone.len() + recovery.moved_out.len() <= recovery.restarts
            && (self.pass.is_some() || recovery.restarts == 0)
    }

    fn set_drives(&mut self, drives: BTreeSet<String>) {
        if self.links.keys().ne(drives.iter()) {
            if self.pass.is_none() {
                self.pass = Some(Uuid::new_v4());
            }
            self.links = drives.into_iter().map(|id| (id, None)).collect();
        }
        self.work = self
            .links
            .first_key_value()
            .map(|(drive, _)| DriveWork::new(drive.clone()));
    }

    fn restart(&mut self, drive: String, restart: Restart) -> Result<()> {
        if self.recovery.restarts >= MAX_RESTARTS {
            tracing::warn!(
                reason = "msgraph_enumeration_restart_limit",
                max_restarts = MAX_RESTARTS,
                "Graph enumeration did not complete within its restart budget"
            );
            return Err(DocError::Unavailable);
        }
        self.recovery.restarts += 1;
        let link = match restart {
            Restart::Scan(link) => link,
            Restart::Tombstone(key) => {
                self.recovery.confirmed_gone.insert(key);
                None
            }
            Restart::MoveOut(key) => {
                self.recovery.moved_out.insert(key);
                None
            }
        };
        self.inventory = None;
        self.pass = Some(Uuid::new_v4());
        for checkpoint in self.links.values_mut() {
            *checkpoint = None;
        }
        self.links.insert(drive, link);
        self.work = self
            .links
            .first_key_value()
            .map(|(drive, _)| DriveWork::new(drive.clone()));
        Ok(())
    }

    fn next_drive(&mut self, finished: &str) -> bool {
        self.work = self
            .links
            .range::<str, _>((
                std::ops::Bound::Excluded(finished),
                std::ops::Bound::Unbounded,
            ))
            .next()
            .map(|(drive, _)| DriveWork::new(drive.clone()));
        self.work.is_some()
    }
}

impl GraphSource {
    pub(crate) async fn list_inner(
        &self,
        cursor: Option<&Cursor>,
        limits: DocLimits,
        known: &mut dyn KnownDocumentLookup,
        deadline: Instant,
    ) -> Result<DocumentSyncPage> {
        if limits.max_items == 0 {
            return Err(DocError::Invalid);
        }
        let (mut state, previous_pass) = match cursor {
            Some(cursor) => {
                cursor.validate()?;
                let value: serde_json::Value =
                    serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
                if value.get("binding").and_then(serde_json::Value::as_str)
                    != Some(self.cursor_binding.as_str())
                {
                    return Err(DocError::OutOfScope);
                }
                match value.get("version").and_then(serde_json::Value::as_u64) {
                    Some(1 | 2) => (State::baseline(&self.cursor_binding), None),
                    Some(version) if version == u64::from(CURSOR_VERSION) => {
                        let state: State =
                            serde_json::from_value(value).map_err(|_| DocError::Invalid)?;
                        let pass = state.pass;
                        (state, pass)
                    }
                    _ => return Err(DocError::OutOfScope),
                }
            }
            None => (State::baseline(&self.cursor_binding), None),
        };
        if !state.valid_recovery()
            || state.inventory.is_some()
                && (state.work.is_some() || !matches!(self.scope, Scope::Site { .. }))
            || state.work.as_ref().is_some_and(|work| {
                !work.valid_traversal(state.pass.is_some(), self.folder_id().is_some())
            })
        {
            return Err(DocError::Invalid);
        }
        let started = Instant::now();
        let mut listing = Listing {
            known,
            limits,
            pass: state.pass.is_some(),
            continuing_pass: previous_pass.is_some(),
            observed: BTreeSet::new(),
            changes: Vec::new(),
            skips: Vec::new(),
            seen: Vec::new(),
            deadline,
            defer_at: started + deadline.saturating_duration_since(started) / 2,
            work_count: 0,
        };
        let more = self.advance(&mut state, &mut listing).await?;
        let mut pass = state.pass;
        if !more {
            state.pass = None;
            state.recovery = Recovery::default();
        }
        let next_cursor = match state.cursor() {
            Err(DocError::TooLarge)
                if state
                    .work
                    .as_ref()
                    .is_some_and(|work| !work.folders.is_empty()) =>
            {
                let work = state.work.take().ok_or(DocError::Invalid)?;
                let restart = work
                    .inspecting_root_key()?
                    .map_or(Restart::Scan(None), Restart::MoveOut);
                state.restart(work.drive, restart)?;
                listing.clear();
                pass = state.pass;
                state.cursor()?
            }
            cursor => cursor?,
        };
        let enumeration = pass.map(|id| EnumerationPass {
            id: id.to_string(),
            scope: self.scope_id.clone(),
            first: previous_pass != Some(id),
            complete: !more,
            seen: listing.seen,
        });
        let result = DocumentSyncPage::from(DocumentListing {
            page: ChangePage {
                changes: listing.changes,
                skipped: listing.skips,
                next_cursor: Some(next_cursor),
                more,
            },
            enumeration,
        });
        let result = match previous_pass {
            Some(previous) if pass.is_some_and(|id| id != previous) => {
                result.superseding(previous.to_string())
            }
            _ => result,
        };
        result.validate(cursor, limits.max_items)?;
        Ok(result)
    }

    async fn advance(&self, state: &mut State, out: &mut Listing<'_>) -> Result<bool> {
        if state.work.is_none() {
            let Some(drives) = self.inventory(state, out.deadline).await? else {
                return Ok(true);
            };
            state.set_drives(drives);
        }
        for restarted in [false, true] {
            let Some(mut work) = state.work.take() else {
                return Ok(false);
            };
            let drive = work.drive.clone();
            if !valid_component(&drive)
                || work.folders.len() > MAX_FOLDER_DEPTH
                || matches!(&self.scope, Scope::Drive { drive_id, .. } if drive != *drive_id)
            {
                return Err(DocError::OutOfScope);
            }
            let link = state.links.get_mut(&drive).ok_or(DocError::Invalid)?;
            out.pass = state.pass.is_some();
            match self
                .read_drive(link, &mut work, &mut state.recovery, out)
                .await?
            {
                Progress::More => {
                    state.work = Some(work);
                    return Ok(true);
                }
                Progress::Done => return Ok(state.next_drive(&drive)),
                Progress::Restart(restart) => {
                    if restarted {
                        return Err(DocError::Unavailable);
                    }
                    let drift = work.position.index != 0 || !work.folders.is_empty();
                    state.restart(drive.clone(), restart)?;
                    out.clear();
                    if drift || state.work.as_ref().is_some_and(|work| work.drive != drive) {
                        return Ok(true);
                    }
                }
            }
        }
        Err(DocError::Unavailable)
    }

    async fn inventory(
        &self,
        state: &mut State,
        deadline: Instant,
    ) -> Result<Option<BTreeSet<String>>> {
        let site = match &self.scope {
            Scope::Drive { drive_id, .. } => return Ok(Some(BTreeSet::from([drive_id.clone()]))),
            Scope::Site { site_id } => site_id,
        };
        let mut inventory = state.inventory.take().unwrap_or_default();
        let url = match &inventory.next {
            Some(link) => self.continuation(link, Continuation::SiteDrives(site))?,
            None => self.route(&["sites", site, "drives"])?,
        };
        let page = self.read_libraries(site, url.clone(), deadline).await?;
        inventory.ids.extend(page.ids);
        if let Some(next) = page.next {
            inventory.cycle.advance(&url, &next)?;
            inventory.next = Some(next.into());
            state.inventory = Some(inventory);
            return Ok(None);
        }
        Ok(Some(inventory.ids))
    }

    async fn read_drive(
        &self,
        link: &mut Option<String>,
        work: &mut DriveWork,
        recovery: &mut Recovery,
        out: &mut Listing<'_>,
    ) -> Result<Progress> {
        let scope = Continuation::DriveDelta(&work.drive);
        let url = match link {
            Some(link) => self.continuation(link, scope)?,
            None => self.collection_route(&["drives", &work.drive, "root", "delta"])?,
        };
        let response = self.http.get(url.clone(), out.deadline).await?;
        if response.status() == StatusCode::GONE {
            let restart = response
                .headers()
                .get(LOCATION)
                .map(|value| {
                    self.continuation(value.to_str().map_err(|_| DocError::Invalid)?, scope)
                })
                .transpose()?;
            return Ok(Progress::Restart(Restart::Scan(restart.map(Into::into))));
        }
        let page: Collection<DriveItem> = http::json(response).await?;
        let (next, terminal) = match (page.next, page.delta) {
            (Some(link), None) => (link, false),
            (None, Some(link)) => (link, true),
            _ => return Err(DocError::Invalid),
        };
        let next = self.continuation(&next, scope)?;
        if !terminal && next == url {
            return Err(DocError::Invalid);
        }
        let entries = entries(&work.drive, page.value)?;
        if !work.position.resume(&entries)? {
            return Ok(Progress::Restart(Restart::Scan(None)));
        }

        let mut folders = BTreeMap::new();
        while out.can_read() {
            if !work.folders.is_empty() {
                match self
                    .read_children(work, &mut folders, recovery, out)
                    .await?
                {
                    Progress::Done => work.inspecting_move = false,
                    progress => return Ok(progress),
                }
                continue;
            }
            let Some(entry) = entries.get(work.position.index) else {
                break;
            };
            let drive = &work.drive;
            // A tombstone can invalidate observations from any earlier
            // entry in this drive, including entries processed on this page.
            let earlier_pages = work.cycle.span != 0 || work.position.index != 0;
            let mut still_gone = false;
            let mut restored_metadata = None;
            if !recovery.confirmed_gone.is_empty() {
                let key = fingerprint(&(drive, &entry.id))?;
                if recovery.confirmed_gone.contains(&key) {
                    if !matches!(entry.kind, EntryKind::Deleted { .. }) {
                        restored_metadata = self.metadata(drive, &entry.id, out.deadline).await?;
                    }
                    still_gone = restored_metadata.is_none();
                    if !still_gone {
                        recovery.confirmed_gone.remove(&key);
                    }
                }
            }
            let restart = match entry.kind {
                _ if still_gone => None,
                EntryKind::Folder if !out.pass => {
                    work.folders.push(FolderPosition::new(entry.id.clone()));
                    None
                }
                EntryKind::Folder
                    if earlier_pages
                        && self
                            .folder_id()
                            .is_some_and(|selected| selected != entry.id) =>
                {
                    let metadata = match restored_metadata {
                        Some(metadata) => metadata,
                        None => self
                            .metadata(drive, &entry.id, out.deadline)
                            .await?
                            .ok_or(DocError::Unavailable)?,
                    };
                    if metadata.root.is_none() {
                        let location = self
                            .locate(drive, &metadata, &mut folders, out.deadline)
                            .await?;
                        if location.path.is_some() {
                            recovery
                                .moved_out
                                .remove(&fingerprint(&(drive, &entry.id))?);
                        } else if !recovery.contains_moved_out(
                            drive,
                            std::iter::once(entry.id.as_str())
                                .chain(location.ancestors.iter().map(String::as_str)),
                        )? {
                            // The folder's cached parent can predate the move
                            // just detected by reading its metadata.
                            folders.remove(&entry.id);
                            work.folders.push(FolderPosition::new(entry.id.clone()));
                            work.inspecting_move = true;
                        }
                    }
                    None
                }
                EntryKind::File => {
                    let moved_out = self
                        .refresh_item(
                            drive,
                            &entry.id,
                            restored_metadata,
                            &mut folders,
                            &mut recovery.moved_out,
                            out,
                        )
                        .await?;
                    // A descendant can prove a folder live before Graph
                    // emits the folder itself in delta.
                    for ancestor in folders.keys() {
                        if recovery.confirmed_gone.is_empty() {
                            break;
                        }
                        recovery
                            .confirmed_gone
                            .remove(&fingerprint(&(drive, ancestor))?);
                    }
                    // Delta entries are deduplicated within a vendor page.
                    // Only a prior page could already have marked this file.
                    if moved_out && work.cycle.span != 0 {
                        let key = fingerprint(&(drive, &entry.id))?;
                        let visited = !recovery.moved_out.contains(&key)
                            && out.has_visit(&format!("{drive}:{}", entry.id)).await?;
                        visited.then_some(Restart::MoveOut(key))
                    } else {
                        None
                    }
                }
                EntryKind::Deleted { .. }
                    if (!out.pass || earlier_pages)
                        && self.tombstone(drive, entry, out).await? =>
                {
                    Some(Restart::Tombstone(fingerprint(&(drive, &entry.id))?))
                }
                _ => None,
            };
            if let Some(restart) = restart {
                return Ok(Progress::Restart(restart));
            }
            work.position.index += 1;
            out.work_count += 1;
        }

        if work.position.index < entries.len() || !work.folders.is_empty() {
            return Ok(Progress::More);
        }
        if !terminal {
            work.cycle.advance(&url, &next)?;
        }
        *link = Some(next.into());
        work.position = PageOffset::default();
        if terminal {
            Ok(Progress::Done)
        } else {
            Ok(Progress::More)
        }
    }

    fn collection_route(&self, parts: &[&str]) -> Result<Url> {
        let mut route = self.route(parts)?;
        route
            .query_pairs_mut()
            .append_pair("$top", GRAPH_PAGE_SIZE)
            .append_pair(
                "$select",
                "id,file,folder,root,deleted,remoteItem,package,eTag,cTag,parentReference,name",
            );
        Ok(route)
    }

    async fn read_children(
        &self,
        work: &mut DriveWork,
        folders: &mut BTreeMap<String, Folder>,
        recovery: &mut Recovery,
        out: &mut Listing<'_>,
    ) -> Result<Progress> {
        let inspecting = work.inspecting_root_key()?;
        let drive = work.drive.as_str();
        let stack = &mut work.folders;
        let mut pages = BTreeMap::new();
        while let Some(frame) = stack.last_mut() {
            if !valid_component(&frame.id) {
                return Err(DocError::OutOfScope);
            }
            let scope = Continuation::Children {
                drive,
                item: &frame.id,
            };
            let url = match &frame.next {
                Some(link) => self.continuation(link, scope)?,
                None => {
                    self.collection_route(&["drives", drive, "items", &frame.id, "children"])?
                }
            };
            if let std::collections::btree_map::Entry::Vacant(slot) = pages.entry(url.clone()) {
                if !out.can_read() {
                    return Ok(Progress::More);
                }
                let response = self.http.get(url.clone(), out.deadline).await?;
                if response.status() == StatusCode::NOT_FOUND {
                    return Ok(Progress::Restart(Restart::Scan(None)));
                }
                let page: Collection<DriveItem> = http::json(response).await?;
                if page.delta.is_some() {
                    return Err(DocError::Invalid);
                }
                let next = page
                    .next
                    .as_deref()
                    .map(|link| self.continuation(link, scope))
                    .transpose()?;
                if next.as_ref() == Some(&url) {
                    return Err(DocError::Invalid);
                }
                let items = entries(drive, page.value)?;
                if !frame.offset.resume(&items)? {
                    return Ok(Progress::Restart(Restart::Scan(None)));
                }
                slot.insert((items, next));
            }
            let (items, next) = &pages[&url];
            let Some(item) = items.get(frame.offset.index) else {
                if items.is_empty() {
                    out.work_count += 1;
                }
                if let Some(next) = next {
                    frame.cycle.advance(&url, next)?;
                    if pages.contains_key(next) {
                        return Err(DocError::Invalid);
                    }
                    frame.next = Some(next.to_string());
                    frame.offset = PageOffset::default();
                } else {
                    stack.pop();
                }
                continue;
            };
            if !out.can_read() {
                return Ok(Progress::More);
            }
            frame.offset.index += 1;
            match item.kind {
                EntryKind::File => {
                    if let Some(root_key) = &inspecting {
                        let item_id = format!("{drive}:{}", item.id);
                        if !recovery
                            .moved_out
                            .contains(&fingerprint(&(drive, &item.id))?)
                            && out.has_visit(&item_id).await?
                        {
                            let metadata = self
                                .metadata(drive, &item.id, out.deadline)
                                .await?
                                .ok_or(DocError::Unavailable)?;
                            if self
                                .locate(drive, &metadata, folders, out.deadline)
                                .await?
                                .path
                                .is_none()
                            {
                                return Ok(Progress::Restart(Restart::MoveOut(root_key.clone())));
                            }
                        }
                    } else {
                        self.refresh_item(
                            drive,
                            &item.id,
                            None,
                            folders,
                            &mut recovery.moved_out,
                            out,
                        )
                        .await?;
                    }
                }
                EntryKind::Folder
                    if inspecting.is_some()
                        && recovery.contains_moved_out(drive, [item.id.as_str()])? => {}
                EntryKind::Folder => {
                    if stack.iter().any(|frame| frame.id == item.id) {
                        return Err(DocError::Invalid);
                    }
                    if stack.len() >= MAX_FOLDER_DEPTH {
                        return Ok(Progress::Restart(
                            inspecting.map_or(Restart::Scan(None), Restart::MoveOut),
                        ));
                    }
                    stack.push(FolderPosition::new(item.id.clone()));
                }
                EntryKind::Deleted { .. } => return Err(DocError::Invalid),
            }
            out.work_count += 1;
        }
        Ok(Progress::Done)
    }

    async fn tombstone(&self, drive: &str, entry: &Entry, out: &mut Listing<'_>) -> Result<bool> {
        let EntryKind::Deleted { folder, file } = entry.kind else {
            return Err(DocError::Invalid);
        };
        let id = entry.id.as_str();
        let item_id = format!("{drive}:{id}");
        let needs_membership = out.pass || self.folder_id().is_some();
        let known =
            !folder && (!file || needs_membership) && out.known.lookup(&item_id).await?.is_some();
        let may_be_folder = folder || (!file && !known);
        if needs_membership && !known && !may_be_folder {
            return Ok(false);
        }
        // Graph may repeat an item on later pages; verify that the tombstone
        // still describes the item before issuing a durable denial.
        if self.metadata(drive, id, out.deadline).await?.is_some() {
            return Ok(false);
        }
        if out.pass || may_be_folder {
            // Restart to discard visit marks for a deleted file or for
            // descendants that a folder tombstone omitted.
            return Ok(true);
        }
        if out.observed.insert(item_id.clone()) {
            out.changes.push(DocChange::Delete {
                id: item_id,
                scope: self.scope_id.clone(),
            });
        }
        Ok(false)
    }

    async fn refresh_item(
        &self,
        drive: &str,
        id: &str,
        restored_metadata: Option<DriveItem>,
        folders: &mut BTreeMap<String, Folder>,
        moved_out: &mut BTreeSet<String>,
        out: &mut Listing<'_>,
    ) -> Result<bool> {
        let item_id = format!("{drive}:{id}");
        if !out.observed.insert(item_id.clone()) {
            return Ok(false);
        }
        // A 404 alone is insufficient to distinguish a visibility race
        // from deletion. Refuse the page without advancing the checkpoint.
        let metadata = match restored_metadata {
            Some(metadata) => metadata,
            None => self
                .metadata(drive, id, out.deadline)
                .await?
                .ok_or(DocError::Unavailable)?,
        };
        let location = self.locate(drive, &metadata, folders, out.deadline).await?;
        let Some(path) = location.path else {
            if out.pass {
                out.observed.remove(&item_id);
                return Ok(true);
            }
            if out.known.lookup(&item_id).await?.is_some() {
                out.changes.push(DocChange::Delete {
                    id: item_id,
                    scope: self.scope_id.clone(),
                });
            }
            return Ok(false);
        };
        for observed in std::iter::once(id).chain(location.ancestors.iter().map(String::as_str)) {
            if moved_out.is_empty() {
                break;
            }
            moved_out.remove(&fingerprint(&(drive, observed))?);
        }
        let (path, version, media_type) = match document_fields(&metadata, path) {
            Ok(fields) => fields,
            Err(reason) => {
                out.skips.push(DocSkip {
                    id: Some(item_id),
                    reason,
                });
                return Ok(false);
            }
        };
        let item = DocumentRef {
            id: item_id,
            scope: self.scope_id.clone(),
            path,
            version,
            size: metadata.size,
            media_type,
            modified_at: metadata.last_modified_date_time.ok_or(DocError::Invalid)?,
            read_principals: self.permissions(drive, id, out.deadline).await?,
            export_media_type: None,
        };
        let known = out.known.lookup(&item.id).await?;
        record(known, item, out);
        Ok(false)
    }
}

fn document_fields(
    metadata: &DriveItem,
    path: Result<LogicalPath>,
) -> Result<(LogicalPath, String, String)> {
    let path = path?;
    let media_type = metadata.media()?.to_owned();
    Ok((path, metadata.version()?.to_owned(), media_type))
}

fn record(previous: Option<KnownDocument>, item: DocumentRef, out: &mut Listing<'_>) {
    let Some(previous) = previous else {
        out.changes.push(DocChange::Upsert { item });
        return;
    };
    let digest = principal_digest(&item.read_principals);
    let version_changed = previous.version != item.version;
    let acl_changed = previous
        .principal_digest
        .as_ref()
        .is_some_and(|old| *old != digest);
    if previous.path != item.path {
        out.changes.push(DocChange::Moved {
            item,
            old_path: previous.path,
        });
    } else if acl_changed && !out.pass {
        out.changes.push(DocChange::AccessChanged { item });
    } else if version_changed || acl_changed || previous.principal_digest.is_none() {
        out.changes.push(DocChange::Upsert { item });
    } else if out.pass {
        out.seen.push(item.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_discards_partial_library_discovery() {
        let mut state = State::baseline("scope-binding");
        state
            .links
            .insert("drive".into(), Some("old-cursor".into()));
        state.inventory = Some(Inventory {
            next: Some("old-inventory-cursor".into()),
            ..Inventory::default()
        });
        state.restart("drive".into(), Restart::Scan(None)).unwrap();
        assert!(state.inventory.is_none());
        assert_eq!(state.links["drive"], None);
        assert_eq!(state.work.unwrap().drive, "drive");
    }
}
